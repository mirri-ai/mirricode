//! The cancellation confession factory — the engine's single constructor for
//! cancellation narratives (architecture §4, 咽喉点 ②).
//!
//! Nothing else may word a cancelled tool call: the scheduler's race and the
//! not-started guards both settle through these functions, `ContextMemory`'s
//! forced settlement path synthesizes through them, and a cooperating tool
//! that settles itself (the MCP bridge) reads the same text. The wording is
//! therefore a contract, not a message: [`CancellationClass::Network`]'s tier
//! is the D-M3 red line — "unknown" plus a "verify" suggestion, never
//! "failed".
//!
//! The class is an ENGINE OPERATION RECORD, not tool semantics (D-M4): it says
//! which way the engine abandoned the call (dropped a network wait, terminated
//! a local process, or simply dropped a generic future), derived from the
//! registry origin that admitted the tool.

use crate::tool::{ToolOutput, ToolResult};
use crate::tool_registry::{ExecutionOrigin, ToolManager};

/// How the engine abandoned a call — the kill-mode tier a confession is
/// worded from.
///
/// Deliberately NOT "what kind of tool this is": the engine never interprets
/// the tool, it only records how it stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancellationClass {
    /// The call was waiting on an external server (MCP): the wait was dropped
    /// after a best-effort `notifications/cancelled`, and the remote side may
    /// or may not have completed the request.
    Network,
    /// The call was running a local process (Bash): the process is force-
    /// terminated, and it may have left intermediate state on disk.
    LocalProcess,
    /// Any other call: the future was dropped, with unknown partial effects.
    Generic,
}

/// The interruption-source note (architecture §1.2 tail): the contract string
/// carried on `note` by every synthetic confession.
///
/// It is also the flag the finalize hook reads to recognize a synthetic
/// confession and bypass itself — a hook must never rewrite the engine's own
/// account of what happened.
pub const CANCELLED_BY_USER_STOP_NOTE: &str = "interrupted by user stop";

/// The confession for a call abandoned while in flight.
///
/// The wording is the contract: per tier it names the kill mode and tells the
/// model to verify state rather than assume an outcome. No tier says
/// "failed" — the engine does not know that it failed, only that it stopped
/// waiting (D-M3).
pub fn midflight_confession(class: CancellationClass) -> ToolResult {
    let text = match class {
        CancellationClass::Network => {
            "The call to the external tool was interrupted by the user's stop. Its outcome \
             is unknown — the request may or may not have been completed by the remote \
             side. Verify the actual state (for example, re-read the target object) before \
             retrying."
        }
        CancellationClass::LocalProcess => {
            "The local process was forcibly terminated by the user's stop and may have left \
             intermediate state behind. Check the affected workspace state before retrying."
        }
        CancellationClass::Generic => {
            "The tool call was interrupted by the user's stop. Its outcome is unknown and \
             it may have left partial effects. Verify the actual state before retrying."
        }
    };
    confession(text)
}

/// The confession for a call the scheduler refused to start because the turn
/// was already cancelled.
pub fn not_started_confession() -> ToolResult {
    confession(
        "The tool call was not started — the turn was stopped by the user before this call \
         began.",
    )
}

/// Build the synthetic result every confession shares: error-shaped, carrying
/// [`CANCELLED_BY_USER_STOP_NOTE`], never a loop-control hint (the settle gate
/// owns how a cancelled turn ends).
fn confession(text: &str) -> ToolResult {
    ToolResult {
        output: ToolOutput::Text(text.to_string()),
        is_error: true,
        note: Some(CANCELLED_BY_USER_STOP_NOTE.to_string()),
        stop_turn: false,
        truncated: false,
        injection: None,
    }
}

/// The kill-mode class of a call to `name`, from the registry that owns the
/// tool's execution.
///
/// Precedence mirrors [`ToolManager::find_tool`] (builtin → user → MCP), so
/// the class always describes the implementation that was actually running —
/// a name registered through two surfaces is classified by the one that
/// executed. Within that, the classification is registry origin plus one
/// engine fact about the local-process tool, never tool semantics.
pub fn cancellation_class_for(name: &str, tools: &ToolManager) -> CancellationClass {
    cancellation_class_for_origin(name, tools.execution_origin(name))
}

/// The kill-mode class for a call whose origin the caller has already
/// resolved — the form the execution pipeline uses, so the class is derived
/// from the SAME resolution (and therefore the same turn's table view) that
/// produced the tool handle the call runs.
pub fn cancellation_class_for_origin(
    name: &str,
    origin: Option<ExecutionOrigin>,
) -> CancellationClass {
    match origin {
        // The builtin Bash tool runs a local process; the engine force-
        // terminates it. (Until a process-level termination record exists,
        // the tool name is the engine's own operation record of "this call
        // ran a local process" — it is not an inference about the tool.)
        Some(ExecutionOrigin::Builtin) if name.eq_ignore_ascii_case("bash") => {
            CancellationClass::LocalProcess
        }
        Some(ExecutionOrigin::Mcp) => CancellationClass::Network,
        Some(ExecutionOrigin::Builtin | ExecutionOrigin::User) | None => CancellationClass::Generic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EngineResult;
    use crate::tool::{Tool, ToolExecution};
    use std::sync::Arc;

    fn text(r: &ToolResult) -> String {
        match &r.output {
            ToolOutput::Text(t) => t.clone(),
            _ => panic!("text expected"),
        }
    }

    #[test]
    fn should_word_a_network_class_confession_as_unknown_with_verify_and_never_failed() {
        // Given/When: a network-class call abandoned mid-flight by the user's stop
        let r = midflight_confession(CancellationClass::Network);
        let lower = text(&r).to_lowercase();
        // Then: the four D-M3 clauses (mirrors the wire-level red-line test)
        assert!(lower.contains("unknown"));
        assert!(lower.contains("verify"));
        assert!(!lower.contains("failed"));
        assert_eq!(r.note.as_deref(), Some(CANCELLED_BY_USER_STOP_NOTE));
    }

    #[test]
    fn should_word_a_local_process_confession_as_terminated_with_partial_state_hint() {
        let r = midflight_confession(CancellationClass::LocalProcess);
        let lower = text(&r).to_lowercase();
        assert!(lower.contains("terminated"));
        assert!(lower.contains("intermediate") || lower.contains("partial"));
        assert!(!lower.contains("failed"));
        assert_eq!(r.note.as_deref(), Some(CANCELLED_BY_USER_STOP_NOTE));
    }

    #[test]
    fn should_word_a_generic_confession_as_unknown_with_partial_effects_hint() {
        let r = midflight_confession(CancellationClass::Generic);
        let lower = text(&r).to_lowercase();
        assert!(lower.contains("unknown"));
        assert!(lower.contains("partial"));
        assert!(lower.contains("verify"));
        assert!(!lower.contains("failed"));
        assert_eq!(r.note.as_deref(), Some(CANCELLED_BY_USER_STOP_NOTE));
    }

    #[test]
    fn should_word_a_not_started_confession_as_not_executed() {
        let r = not_started_confession();
        assert!(text(&r).to_lowercase().contains("not started"));
        assert_eq!(r.note.as_deref(), Some(CANCELLED_BY_USER_STOP_NOTE));
    }

    #[test]
    fn should_never_word_any_tier_as_failed() {
        // The D-M3 red line holds for every tier, not only the network one:
        // a confession may say "unknown", never "failed".
        for class in [
            CancellationClass::Network,
            CancellationClass::LocalProcess,
            CancellationClass::Generic,
        ] {
            let lower = text(&midflight_confession(class)).to_lowercase();
            assert!(
                !lower.contains("failed"),
                "{class:?} tier must not say failed: {lower}"
            );
        }
        let not_started = text(&not_started_confession()).to_lowercase();
        assert!(!not_started.contains("failed"), "{not_started}");
    }

    #[test]
    fn should_never_set_loop_control_or_injection_on_a_confession() {
        // A synthetic result must not steer the loop: `stop_turn` would end
        // the turn a second time, `injection` would plant model instructions.
        for r in [
            midflight_confession(CancellationClass::Network),
            midflight_confession(CancellationClass::LocalProcess),
            midflight_confession(CancellationClass::Generic),
            not_started_confession(),
        ] {
            assert!(r.is_error, "a confession is an error result");
            assert!(!r.stop_turn);
            assert!(r.injection.is_none());
        }
    }

    #[test]
    fn should_keep_every_midflight_confession_short_enough_to_read_mid_loop() {
        // A confession is a tool result the model reads mid-loop; the spec
        // calls for an actionable hint, not an essay — the failure mode a
        // growing tier table drifts into.
        for class in [
            CancellationClass::Network,
            CancellationClass::LocalProcess,
            CancellationClass::Generic,
        ] {
            let words = text(&midflight_confession(class))
                .split_whitespace()
                .count();
            assert!(words <= 60, "{class:?} tier is {words} words");
        }
    }

    /// A minimal named tool — registered only, never executed (the same
    /// fixture shape `tool_registry::mod`'s whitelist tests use).
    struct StubTool {
        name: String,
        parameters: serde_json::Value,
    }

    impl StubTool {
        #[allow(clippy::new_ret_no_self)] // a test helper handing out trait objects
        fn new(name: &str) -> Arc<dyn Tool> {
            Arc::new(Self {
                name: name.to_string(),
                parameters: serde_json::json!({}),
            })
        }
    }

    impl Tool for StubTool {
        fn name(&self) -> &str {
            &self.name
        }

        fn description(&self) -> &str {
            "stub tool for the confession factory tests"
        }

        fn parameters(&self) -> &serde_json::Value {
            &self.parameters
        }

        fn resolve_execution(&self, _input: serde_json::Value) -> EngineResult<ToolExecution> {
            unreachable!("the factory tests never execute the stub tool")
        }
    }

    #[test]
    fn should_classify_by_registry_origin_not_tool_semantics() {
        // Given an mcp-registered tool and a builtin tool
        let mut tools = ToolManager::new();
        tools.register_mcp_tool("srv".into(), StubTool::new("mcp__srv__X"));
        tools.register_builtin(StubTool::new("Bash"));

        // Then: registry origin decides the class
        assert_eq!(
            cancellation_class_for("mcp__srv__X", &tools),
            CancellationClass::Network
        );
        assert_eq!(
            cancellation_class_for("Bash", &tools),
            CancellationClass::LocalProcess
        );
    }

    #[test]
    fn should_classify_by_the_registry_that_executes_when_a_name_is_in_both() {
        // Given a name registered through BOTH surfaces (the brief's fixture
        // shape: an mcp tool literally named "Bash" beside the builtin)
        let mut tools = ToolManager::new();
        tools.register_mcp_tool("srv".into(), StubTool::new("Bash"));
        tools.register_builtin(StubTool::new("Bash"));

        // Then the registry that EXECUTED the tool wins, and that is the
        // one `find_tool` resolves to at prepare time — builtin first. A
        // "mcp membership first" order would word the call as a network
        // interruption while the engine actually ran the local binary.
        assert_eq!(
            cancellation_class_for("Bash", &tools),
            CancellationClass::LocalProcess
        );
    }

    #[test]
    fn should_classify_a_user_tool_as_generic_when_it_is_not_a_local_process_tool() {
        let mut tools = ToolManager::new();
        tools.register_user_tool(StubTool::new("host_side_thing"));
        assert_eq!(
            cancellation_class_for("host_side_thing", &tools),
            CancellationClass::Generic
        );
        assert_eq!(
            cancellation_class_for("TotallyUnknown", &tools),
            CancellationClass::Generic,
            "a name in no registry falls back to the generic tier"
        );
    }

    #[test]
    fn should_classify_as_network_when_only_mcp_owns_a_builtin_like_name() {
        // Registry origin decides, not the name's resemblance to a builtin:
        // an MCP server exposing a tool called "Bash" is a network call.
        let mut tools = ToolManager::new();
        tools.register_mcp_tool("srv".into(), StubTool::new("Bash"));
        assert_eq!(
            cancellation_class_for("Bash", &tools),
            CancellationClass::Network
        );
    }
}
