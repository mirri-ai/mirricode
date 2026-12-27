//! Cursor-style MCP façade: `GetDynamicTools` + `CallDynamicTool` (ADR-10-R5 / SDR-015).
//!
//! When progressive disclosure and the unified façade are both on, qualified
//! `mcp__…` tools stay off the model's tool table; the model discovers and
//! invokes MCP tools only through these two builtins. The host validates
//! `CallDynamicTool` arguments against the target tool's JSON Schema before
//! execution (US6.7 / E2).

use std::sync::{Arc, Weak};

use parking_lot::RwLock;
use regex::Regex;
use serde_json::Value;

use crate::error::EngineResult;
use crate::tool::{
    ExecutableToolContext, ExecutionPlan, Tool, ToolErrorResult, ToolExecution, ToolInputDisplay,
    ToolResult,
};
use crate::tool_registry::arg_converter::convert_tool_args;
use crate::tool_registry::args_validator::ToolArgsValidator;
use crate::tool_registry::{
    LoadableState, ToolManager, CALL_DYNAMIC_TOOL_NAME, GET_DYNAMIC_TOOLS_NAME,
};
use crate::tool_registry::mcp_naming::qualify_tool_name;
use crate::turn_flow::TurnToolHandles;

/// Resolved inner MCP target after expanding a `CallDynamicTool` call at prepare time.
pub(crate) struct ExpandedMcpCall {
    pub tool: std::sync::Arc<dyn Tool>,
    pub qualified_name: String,
    pub args: Value,
}

/// Resolve façade args to the qualified MCP tool and validated inner arguments.
/// Loads deferred tools when `turn_registry` is present (in-turn batch path).
pub(crate) fn expand_call_dynamic_for_prepare(
    tools: &ToolManager,
    turn_registry: Option<&TurnToolHandles>,
    input: &Value,
) -> Result<ExpandedMcpCall, String> {
    if !tools.mcp_unified_facade_active() {
        return Err(
            "CallDynamicTool is only available when progressive disclosure and the MCP unified \
             façade are enabled."
                .to_string(),
        );
    }
    let namespace = input
        .get("namespace")
        .and_then(Value::as_str)
        .ok_or_else(|| "CallDynamicTool requires `namespace`.".to_string())?;
    let local_tool = input
        .get("toolName")
        .and_then(Value::as_str)
        .ok_or_else(|| "CallDynamicTool requires `toolName`.".to_string())?;
    let mut arguments = input
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    if !arguments.is_object() {
        return Err(
            "CallDynamicTool `arguments` must be a JSON object when provided.".to_string(),
        );
    }
    let qualified = tools
        .resolve_mcp_qualified_name(namespace, local_tool)
        .ok_or_else(|| tools.suggest_call_dynamic_tool_miss(namespace, local_tool))?;

    let state = tools.loadable_state(&qualified);
    if state == LoadableState::Absent {
        return Err(format!(
            "CallDynamicTool: tool \"{local_tool}\" in namespace \"{namespace}\" is not available \
             under the current tool policy."
        ));
    }
    if state == LoadableState::Unloaded {
        let Some(handles) = turn_registry else {
            return Err(
                "CallDynamicTool cannot load deferred tools outside an active turn.".to_string(),
            );
        };
        handles.write().load_mcp_tool(&qualified);
    }

    let inner = tools
        .find_mcp_tool_for_facade_execution(&qualified)
        .ok_or_else(|| format!("CallDynamicTool: internal error resolving \"{qualified}\"."))?;
    let schema = inner.parameters();
    convert_tool_args(&qualified, schema, &mut arguments);
    match ToolArgsValidator::new(schema) {
        Ok(validator) => {
            if let Err(err) = validator.validate(&arguments) {
                return Err(format!(
                    "CallDynamicTool: invalid arguments for \"{local_tool}\" in namespace \
                     \"{namespace}\": {err}"
                ));
            }
        }
        Err(e) => {
            return Err(format!(
                "CallDynamicTool: cannot compile parameter schema for \"{local_tool}\": {e}"
            ));
        }
    }
    Ok(ExpandedMcpCall {
        tool: inner,
        qualified_name: qualified,
        args: arguments,
    })
}

/// `GetDynamicTools` — list MCP tools grouped by server namespace.
pub struct GetDynamicToolsTool {
    tool_manager: Weak<RwLock<ToolManager>>,
}

impl GetDynamicToolsTool {
    pub fn new(tool_manager: Weak<RwLock<ToolManager>>) -> Self {
        Self { tool_manager }
    }
}

impl Tool for GetDynamicToolsTool {
    fn name(&self) -> &str {
        GET_DYNAMIC_TOOLS_NAME
    }

    fn description(&self) -> &str {
        "Discover tools available through dynamic namespaces (for example MCP servers). \
         Call with no arguments for the full catalog, or with `namespace` / `pattern` / \
         `toolName` to narrow results. Always inspect a tool's schema with `toolName` \
         before invoking it via CallDynamicTool."
    }

    fn parameters(&self) -> &Value {
        static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "namespace": {
                        "type": "string",
                        "description": "Dynamic namespace to inspect, e.g. an MCP server id from mcp.json."
                    },
                    "toolName": {
                        "type": "string",
                        "description": "Tool name within the namespace. Requires namespace to be set."
                    },
                    "pattern": {
                        "type": "string",
                        "description": "RE2 regex pattern to search namespace names, tool names and descriptions (max 256 chars). Matching ignores case."
                    }
                },
                "additionalProperties": false
            })
        })
    }

    fn resolve_execution(&self, input: Value) -> EngineResult<ToolExecution> {
        let namespace = input
            .get("namespace")
            .and_then(Value::as_str)
            .map(str::to_string);
        let tool_name = input
            .get("toolName")
            .and_then(Value::as_str)
            .map(str::to_string);
        let pattern = input
            .get("pattern")
            .and_then(Value::as_str)
            .map(str::to_string);
        if tool_name.is_some() && namespace.is_none() {
            return Ok(ToolExecution::Error(ToolErrorResult {
                message: "GetDynamicTools: `toolName` requires `namespace`.".to_string(),
            }));
        }
        if let Some(ref pat) = pattern
            && pat.len() > 256
        {
            return Ok(ToolExecution::Error(ToolErrorResult {
                message: "GetDynamicTools: `pattern` must be at most 256 characters.".to_string(),
            }));
        }

        let tool_manager = self.tool_manager.clone();
        Ok(ToolExecution::Runnable {
            plan: ExecutionPlan {
                accesses: Vec::new(),
                display: ToolInputDisplay::Generic {
                    summary: crate::session::approval_payload::NonEmptyString::new(
                        "Listing dynamic tools".to_string(),
                    )
                    .expect("literal"),
                },
                approval_rule: GET_DYNAMIC_TOOLS_NAME.to_string(),
                stop_batch_after_this: false,
            },
            execute: Box::new(move |ctx| {
                Box::pin(async move {
                    let manager = match resolve_manager(&tool_manager, &ctx) {
                        Ok(m) => m,
                        Err(msg) => return ToolResult::error(msg),
                    };
                    let manager = manager.read();
                    if !manager.mcp_unified_facade_active() {
                        return ToolResult::error(
                            "GetDynamicTools is only available when progressive disclosure and \
                             the MCP unified façade are enabled.",
                        );
                    }
                    ToolResult::success(format_get_dynamic_tools(
                        &manager,
                        namespace.as_deref(),
                        tool_name.as_deref(),
                        pattern.as_deref(),
                    ))
                })
            }),
        })
    }
}

/// `CallDynamicTool` — resolve namespace + tool name, validate args, execute MCP tool.
pub struct CallDynamicToolTool {
    #[allow(dead_code)] // Prepare-time expansion uses TurnToolHandles; kept for registry wiring symmetry.
    tool_manager: Weak<RwLock<ToolManager>>,
}

impl CallDynamicToolTool {
    pub fn new(tool_manager: Weak<RwLock<ToolManager>>) -> Self {
        Self { tool_manager }
    }
}

impl Tool for CallDynamicToolTool {
    fn name(&self) -> &str {
        CALL_DYNAMIC_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Invoke one tool from a dynamic namespace. Always call GetDynamicTools for the \
         namespace/tool schema before calling. Set `mcpDetails` only for tools from external \
         MCP namespaces. Omit it for first-party tools in the cursor namespace."
    }

    fn parameters(&self) -> &Value {
        static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "namespace": {
                        "type": "string",
                        "description": "Dynamic namespace hosting the tool, e.g. an MCP server id."
                    },
                    "toolName": {
                        "type": "string",
                        "description": "Name of the tool to invoke."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "Arguments to pass to the tool, as described by the tool descriptor."
                    },
                    "mcpDetails": {
                        "type": "object",
                        "description": "MCP-specific call metadata for external MCP tools."
                    },
                    "write_to_file": {
                        "type": "boolean",
                        "description": "When true, large results may be written to agent-tools folder."
                    }
                },
                "required": ["namespace", "toolName"],
                "additionalProperties": false
            })
        })
    }

    fn resolve_execution(&self, _input: Value) -> EngineResult<ToolExecution> {
        Ok(ToolExecution::Error(ToolErrorResult {
            message: "CallDynamicTool resolves through the engine prepare path (expand to the \
                        target MCP tool before authorization)."
                .to_string(),
        }))
    }
}

fn resolve_manager(
    weak: &Weak<RwLock<ToolManager>>,
    ctx: &ExecutableToolContext,
) -> Result<Arc<RwLock<ToolManager>>, String> {
    if let Some(scope) = ctx.turn_scope.as_ref() {
        return Ok(Arc::clone(scope.tools()));
    }
    weak.upgrade().ok_or_else(|| {
        "MCP unified façade tools are not configured for this agent.".to_string()
    })
}

fn format_get_dynamic_tools(
    manager: &ToolManager,
    namespace: Option<&str>,
    tool_name: Option<&str>,
    pattern: Option<&str>,
) -> String {
    if let (Some(ns), Some(tn)) = (namespace, tool_name) {
        if let Some(qualified) = manager.resolve_mcp_qualified_name(ns, tn)
            && let Some(tool) = manager.find_mcp_tool_for_facade_execution(&qualified)
        {
            return serde_json::to_string_pretty(&serde_json::json!({
                "namespace": ns,
                "toolName": tn,
                "inputSchema": tool.parameters(),
            }))
            .unwrap_or_else(|_| "Failed to serialize tool schema.".to_string());
        }
        return manager.suggest_call_dynamic_tool_miss(ns, tn);
    }

    let regex = pattern.and_then(|pat| Regex::new(&format!("(?i){pat}")).ok());

    let mut by_server: std::collections::BTreeMap<String, Vec<(String, String)>> =
        std::collections::BTreeMap::new();
    for (qualified, entry) in manager.mcp_tool_entries_snapshot() {
        if manager.loadable_state(&qualified) == LoadableState::Absent {
            continue;
        }
        let server = entry.server.clone();
        if let Some(ns) = namespace
            && server != ns
        {
            continue;
        }
        let local = local_tool_name_for_entry(&server, &qualified);
        let desc = entry.tool.description();
        if let Some(re) = &regex {
            let haystack = format!("{server} {local} {desc}");
            if !re.is_match(&haystack) {
                continue;
            }
        }
        by_server.entry(server).or_default().push((local, truncate_desc(desc)));
    }

    if by_server.is_empty() {
        return if namespace.is_some() {
            format!(
                "No tools found in namespace {:?}. Use GetDynamicTools without `namespace` to list \
                 connected servers.",
                namespace
            )
        } else {
            "No MCP tools are registered for this session.".to_string()
        };
    }

    let mut out = String::from("Dynamic tool namespaces:\n");
    for (server, tools) in by_server {
        out.push_str(&format!("\n## {server}\n"));
        for (local, desc) in tools {
            out.push_str(&format!("- {local}: {desc}\n"));
        }
    }
    out.push_str(
        "\nCall GetDynamicTools with `namespace` and `toolName` for a full schema, then \
         CallDynamicTool to invoke.\n",
    );
    out
}

fn local_tool_name_for_entry(server: &str, qualified: &str) -> String {
    let expected = qualify_tool_name(server, "x");
    let prefix = expected.trim_end_matches('x');
    if let Some(rest) = qualified.strip_prefix(prefix) {
        return rest.to_string();
    }
    qualified
        .rsplit_once("__")
        .map(|(_, tail)| tail.to_string())
        .unwrap_or_else(|| qualified.to_string())
}

fn truncate_desc(desc: &str) -> String {
    const MAX: usize = 200;
    if desc.len() <= MAX {
        return desc.to_string();
    }
    format!("{}... [truncated]", &desc[..MAX])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolExecution;
    use std::sync::Arc;

    struct StubMcpTool {
        name: String,
    }

    impl Tool for StubMcpTool {
        fn name(&self) -> &str {
            &self.name
        }
        fn description(&self) -> &str {
            "stub mcp tool"
        }
        fn parameters(&self) -> &Value {
            static S: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
            S.get_or_init(|| serde_json::json!({"type":"object","properties":{"q":{"type":"string"}},"required":["q"]}))
        }
        fn resolve_execution(&self, input: Value) -> EngineResult<ToolExecution> {
            let q = input.get("q").and_then(Value::as_str).unwrap_or("");
            Ok(ToolExecution::Error(ToolErrorResult {
                message: format!("stub ok: {q}"),
            }))
        }
    }

    #[test]
    fn should_resolve_qualified_mcp_name_from_namespace_and_local_tool_when_facade_is_on() {
        let mut tm = ToolManager::new();
        tm.apply_disclosure_tier(&crate::config::ProgressiveDisclosureConfig {
            enabled: true,
            resident_servers: Vec::new(),
            mcp_unified_facade: true,
        });
        let qualified = qualify_tool_name("atlassian", "jira_get_issue");
        tm.register_mcp_tool(
            "atlassian".to_string(),
            Arc::new(StubMcpTool {
                name: qualified.clone(),
            }),
        );
        assert_eq!(
            tm.resolve_mcp_qualified_name("atlassian", "jira_get_issue").as_deref(),
            Some(qualified.as_str())
        );
    }

    #[test]
    fn should_reject_call_dynamic_expand_when_mcp_tool_is_policy_absent() {
        let mut tm = ToolManager::new();
        tm.apply_disclosure_tier(&crate::config::ProgressiveDisclosureConfig {
            enabled: true,
            resident_servers: Vec::new(),
            mcp_unified_facade: true,
        });
        let qualified = qualify_tool_name("atlassian", "jira_get_issue");
        tm.register_mcp_tool(
            "atlassian".to_string(),
            Arc::new(StubMcpTool {
                name: qualified.clone(),
            }),
        );
        tm.set_active_tools(vec!["Echo".to_string()]);
        let input = serde_json::json!({
            "namespace": "atlassian",
            "toolName": "jira_get_issue",
            "arguments": { "q": "x" }
        });
        let err = match expand_call_dynamic_for_prepare(&tm, None, &input) {
            Err(err) => err,
            Ok(_) => panic!("expected policy absent rejection"),
        };
        assert!(
            err.contains("not available"),
            "unexpected: {err}"
        );
    }

    fn facade_tool_manager_with_atlassian_stub() -> (ToolManager, String) {
        let mut tm = ToolManager::new();
        tm.apply_disclosure_tier(&crate::config::ProgressiveDisclosureConfig {
            enabled: true,
            resident_servers: Vec::new(),
            mcp_unified_facade: true,
        });
        let qualified = qualify_tool_name("atlassian", "jira_get_issue");
        tm.register_mcp_tool(
            "atlassian".to_string(),
            Arc::new(StubMcpTool {
                name: qualified.clone(),
            }),
        );
        tm.enable_all_registered();
        (tm, qualified)
    }

    #[test]
    fn should_expand_call_dynamic_and_validate_arguments_via_turn_registry() {
        let (tools, qualified) = facade_tool_manager_with_atlassian_stub();
        let (turn_tm, _) = facade_tool_manager_with_atlassian_stub();
        let handles: TurnToolHandles = Arc::new(RwLock::new(turn_tm));
        let input = serde_json::json!({
            "namespace": "atlassian",
            "toolName": "jira_get_issue",
            "arguments": { "q": "hello" }
        });
        let expanded =
            expand_call_dynamic_for_prepare(&tools, Some(&handles), &input).expect("expand");
        assert_eq!(expanded.qualified_name, qualified);
        assert_eq!(expanded.args["q"], "hello");

        let bad = serde_json::json!({
            "namespace": "atlassian",
            "toolName": "jira_get_issue",
            "arguments": {}
        });
        match expand_call_dynamic_for_prepare(&tools, Some(&handles), &bad) {
            Err(err) => assert!(
                err.contains("invalid arguments"),
                "unexpected: {err}"
            ),
            Ok(_) => panic!("expected schema validation error for missing required q"),
        }
    }
}