//! `RequestDirectoryGrantTool` — the model's application face of the M1
//! command fence's upgrade loop (ADR-002).
//!
//! When a fenced command is denied a file-write outside the authorized
//! roots, the tool result carries a conditional `[command-fence]` marker
//! pointing here. The model reads it and raises a DIRECTORY-grant
//! application: `{ path, justification }`, an absolute directory and one
//! line of why.
//!
//! The application itself is the permission chain's ask: the chain-first
//! `RequestDirectoryGrantAskPolicy` turns this tool's every call into an
//! `Ask` carrying `grant_dir = <path>` (the existing approval card, the
//! existing `approval.decide` grant pipeline). This tool's `execute`
//! therefore only reports the receipt — approving the card is what widens
//! the fence (the root-widening lives in `approval.decide`'s grant path,
//! never in `execute`).

use std::path::{Component, Path, PathBuf};

use crate::error::EngineResult;
use crate::tool::{
    ExecutionPlan, Tool, ToolErrorResult, ToolExecution, ToolInputDisplay, ToolResult,
};

/// The tool name the chain-first policy matches on.
pub const REQUEST_DIRECTORY_GRANT_TOOL_NAME: &str = "RequestDirectoryGrant";

/// The auto-mode refusal (the policy's deny message, and the name the tool
/// points at its result text): auto mode has no approval card to land the
/// application on, so the channel is closed.
pub const AUTO_MODE_CHANNEL_CLOSED_MESSAGE: &str = "命令围栏的目录授权申请在 auto 模式下不可用（auto 模式没有审批卡可承接授权申请，代入围栏按设计放行）。\
     请改为在工作区内完成，或请用户把会话切到 manual / yolo 模式后重试。";

/// `RequestDirectoryGrant` — applies for a directory grant with the user.
pub struct RequestDirectoryGrantTool;

impl RequestDirectoryGrantTool {
    /// Create the tool (no state: the ask is produced by the policy
    /// chain, not by the tool).
    pub fn new() -> Self {
        Self
    }
}

impl Default for RequestDirectoryGrantTool {
    fn default() -> Self {
        Self::new()
    }
}

/// One parsed application: the canonicalized-or-lexical absolute directory
/// and the user-facing justification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryGrantApplication {
    /// The directory the grant would authorize (canonical when it exists,
    /// the lexical absolute form otherwise).
    pub path: PathBuf,
    /// A one-line reason for the user's approval card.
    pub justification: String,
}

/// Parse and validate a call's arguments. Shared by `resolve_execution`
/// and the policy chain so the input verdicts can never disagree.
///
/// - Missing / blank `path` or `justification` → an actionable error.
/// - A relative `path` → an actionable error (a grant is a directory the
///   user authorizes for the whole fence; it must be spelled absolutely).
/// - `~`-rooted paths are refused too: the user home is not known to the
///   tool, so the lexical form would be wrong on every platform.
pub fn parse_application(args: &serde_json::Value) -> Result<DirectoryGrantApplication, String> {
    let path = args
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "RequestDirectoryGrant requires a non-empty 'path' argument — the absolute \
             directory you want the fence widened to"
                .to_string()
        })?;
    let justification = args
        .get("justification")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "RequestDirectoryGrant requires a non-empty 'justification' argument — one line \
             telling the user why you need this directory"
                .to_string()
        })?;
    if path.starts_with('~') {
        return Err(format!(
            "RequestDirectoryGrant requires an absolute directory, not '~'-rooted: '{path}'. \
             Expand it yourself (e.g. '/Users/<you>/proj') and call again."
        ));
    }
    let requested = Path::new(path);
    if !requested.is_absolute() {
        return Err(format!(
            "RequestDirectoryGrant requires an absolute directory path, got the relative \
             path '{path}'. Spell the directory from the filesystem root (e.g. \
             '/Users/<you>/proj/build') and call again."
        ));
    }
    Ok(DirectoryGrantApplication {
        path: canonicalize_or_lexical(requested),
        justification: justification.to_string(),
    })
}

/// The directory a positive answer authorizes: the canonical form when
/// the path exists (so the approval payload's `grant_dir` matches what
/// the workspace classifies), the lexically-normalized absolute form when
/// it does not (the denied write's directory may not exist yet).
fn canonicalize_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        // zero-io-allow: baseline Path IO, see F-T13-2
        return canonical;
    }
    lexical_absolute(path)
}

/// Normalize `.` / `..` segments without touching the filesystem.
fn lexical_absolute(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(path);
    }
    out
}

impl Tool for RequestDirectoryGrantTool {
    fn name(&self) -> &str {
        REQUEST_DIRECTORY_GRANT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "Apply to the user for a directory grant when the command fence denied a file-write \
         outside the session's authorized roots. Use this ONLY after a fenced command failed \
         on a path outside the workspace — the failure text carries a `[command-fence]` \
         marker that names this tool; if that marker is absent, fix the command instead. \
         Pass the ABSOLUTE directory the command needs to write to (not the file, not a \
         relative path) and a one-line justification the user can judge. Every call asks \
         the user to approve; approve with session/persist scope widens the fence to that \
         directory with no new approval. A rejected application leaves the fence unchanged \
         — rework inside the workspace or ask the user directly."
    }

    fn parameters(&self) -> &serde_json::Value {
        static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "The ABSOLUTE directory the fenced command needs to write to (e.g. '/Users/me/proj/.cache/build'). A relative path or a '~' prefix is rejected — spell it from the filesystem root."
                    },
                    "justification": {
                        "type": "string",
                        "description": "One line telling the user why this directory is needed (e.g. 'The build reads and writes its object cache here'). Shown on the approval card."
                    }
                },
                "required": ["path", "justification"],
                "additionalProperties": false
            })
        })
    }

    fn resolve_execution(&self, input: serde_json::Value) -> EngineResult<ToolExecution> {
        let application = match parse_application(&input) {
            Ok(application) => application,
            Err(message) => return Ok(ToolExecution::Error(ToolErrorResult { message })),
        };
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new(format!(
                "apply for a directory grant: `{}`",
                application.path.display()
            ))
            .expect("the grant display carries a non-empty literal prefix"),
        };
        let plan = ExecutionPlan {
            // A grant widens the fence for the directory — a write-scope
            // access declaration for the directory itself.
            accesses: vec![crate::tool::ToolAccess {
                path: Some(application.path.display().to_string()),
                operation: crate::tool::AccessOperation::Write,
                kind: crate::tool::AccessKind::File,
            }],
            display,
            // No always-allow rule facet: the bare tool name, and the ask
            // path never memorizes a grant ask as a session rule (the
            // directory grant itself is the memory).
            approval_rule: REQUEST_DIRECTORY_GRANT_TOOL_NAME.to_string(),
            stop_batch_after_this: false,
        };
        let path = application.path;
        Ok(ToolExecution::Runnable {
            plan,
            execute: Box::new(move |_ctx| {
                Box::pin(async move {
                    // The approved ask already landed (the policy chain
                    // asked BEFORE this call) — the receipt reports the
                    // application; widening happened in `approval.decide`.
                    ToolResult::success(
                        serde_json::to_string_pretty(&serde_json::json!({
                            "decision": "approved",
                            "grantDir": path.display().to_string(),
                            "message": "the user approved the directory grant; the fence now \
                                        covers this directory for the granted scope",
                        }))
                        .unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}")),
                    )
                })
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output_text(result: &ToolResult) -> String {
        match &result.output {
            crate::tool::ToolOutput::Text(text) => text.clone(),
            crate::tool::ToolOutput::Parts(_) => panic!("expected text output"),
        }
    }

    async fn execute_tool(
        tool: &RequestDirectoryGrantTool,
        input: serde_json::Value,
    ) -> ToolResult {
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

    /// Given a relative directory, when the application is parsed, then it
    /// is refused with an actionable message naming the absolute form.
    #[test]
    fn should_reject_a_relative_path_with_an_actionable_message() {
        let error = parse_application(&serde_json::json!({
            "path": "build/cache",
            "justification": "the build writes here"
        }))
        .expect_err("a relative path is never a grant target");
        assert!(error.contains("absolute"), "{error}");
        assert!(error.contains("build/cache"), "names the input: {error}");
    }

    /// Given a blank justification, when the application is parsed, then it
    /// is refused (the approval card needs a reason the user can judge).
    #[test]
    fn should_reject_a_blank_justification() {
        for justification in [serde_json::json!(""), serde_json::json!("   ")] {
            let error = parse_application(&serde_json::json!({
                "path": "/tmp/elsewhere",
                "justification": justification
            }))
            .expect_err("a blank justification is never an application");
            assert!(error.contains("justification"), "{error}");
        }
    }

    /// Given a directory that exists, when the application is parsed, then
    /// the grant target is its canonical form.
    #[test]
    fn should_canonicalize_the_grant_target_when_the_directory_exists() {
        let dir = tempfile::tempdir().unwrap();
        let application = parse_application(&serde_json::json!({
            "path": dir.path().display().to_string(),
            "justification": "fixture"
        }))
        .expect("absolute path");
        assert_eq!(application.path, dir.path().canonicalize().unwrap());
    }

    /// Given a directory that does not exist yet, when the application is
    /// parsed, then the grant target is the lexical absolute form — the
    /// denied write's directory may be created only after the grant.
    #[test]
    fn should_fall_back_to_the_lexical_path_when_the_directory_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not").join("yet").join("..").join("there");
        let application = parse_application(&serde_json::json!({
            "path": missing.display().to_string(),
            "justification": "the build creates it"
        }))
        .expect("absolute path");
        assert_eq!(application.path, dir.path().join("not").join("there"));
    }

    /// Given a valid application, when it reaches the approval gate
    /// (approved), then the tool returns a receipt and performs no root
    /// widening of its own — the grant lives in `approval.decide`.
    #[tokio::test]
    async fn should_return_a_receipt_without_widening_any_root() {
        let dir = tempfile::tempdir().unwrap();
        let result = execute_tool(
            &RequestDirectoryGrantTool::new(),
            serde_json::json!({
                "path": dir.path().display().to_string(),
                "justification": "the build cache lives here"
            }),
        )
        .await;
        assert!(!result.is_error, "{}", output_text(&result));
        let payload: serde_json::Value =
            serde_json::from_str(&output_text(&result)).expect("receipt is JSON");
        assert_eq!(payload["decision"], "approved");
        assert_eq!(
            payload["grantDir"],
            dir.path().canonicalize().unwrap().display().to_string()
        );
    }

    /// Given the tool's execution plan, when the approval rule is read,
    /// then it is the bare tool name — no parameter pattern an
    /// always-allow response could persist.
    #[test]
    fn should_carry_the_bare_tool_name_as_its_approval_rule() {
        let execution = RequestDirectoryGrantTool::new()
            .resolve_execution(serde_json::json!({
                "path": "/tmp/elsewhere",
                "justification": "fixture"
            }))
            .expect("resolve");
        let ToolExecution::Runnable { plan, .. } = execution else {
            panic!("expected runnable execution");
        };
        assert_eq!(plan.approval_rule, "RequestDirectoryGrant");
    }
}
