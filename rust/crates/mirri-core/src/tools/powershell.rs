//! `PowerShellTool` — the model's native Windows shell runner (WO-3).
//!
//! Executes a PowerShell command through the PowerShell interpreter
//! (`pwsh.exe` preferred, `powershell.exe` — Windows PowerShell 5.1 — as the
//! fallback) via the [`OsProcess`](mirri_os::process::OsProcess) abstraction, reusing the Bash tool's
//! execution skeleton (`bash::run_external_command`): closed stdin,
//! concurrent stdout/stderr pumps, the Bash foreground timeout semantics,
//! and turn-cancel kills.
//!
//! Exit codes are honest (WO3-R8): native commands propagate
//! `$LASTEXITCODE` verbatim; cmdlet terminating errors make the PowerShell
//! process exit nonzero itself; a cmdlet's non-terminating error (the
//! PowerShell 5.1 default — error-stream writes that set no `$LASTEXITCODE`)
//! surfaces as exit 1 through the `-not $?` bridge (ADR-WO3-3). Both
//! console encodings are forced to UTF-8 up front, so output decoding is
//! UTF-8 on both sides.
//!
//! First version is foreground-only: the schema carries no
//! `run_in_background` and the description steers long-running work to the
//! Bash tool's background mode.

#[cfg(windows)]
use crate::tools::bash::RunExternalCommandInputs;
use std::path::PathBuf;
use std::sync::Arc;

use mirri_os::DynOsProcess;

use crate::cancel::CancelToken;
use crate::config::CommandFenceConfig;
use crate::error::EngineResult;
use crate::task::{TaskKind, TaskManager};
use crate::tool::{
    AccessKind, AccessOperation, ExecutionPlan, Tool, ToolAccess, ToolExecution, ToolInputDisplay,
    ToolProgressHandle, ToolResult,
};
use crate::tools::fence_policy::CommandFenceInputs;
use crate::tools::tool_execution_error;

// The spawn-and-run phase rides these only on Windows (where the tool is
// registered); importing them there keeps the non-Windows build warning-free.
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use mirri_os::ExecOptions;

#[cfg(windows)]
use crate::tools::bash;

/// Default command timeout when the model does not specify one (seconds) —
/// the Bash foreground semantics (bash.rs's `DEFAULT_TIMEOUT_SECS` mirror;
/// foreground-only, so no background variant exists here).
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Maximum allowed command timeout (seconds). Values above this are clamped —
/// the Bash foreground semantics.
const MAX_TIMEOUT_SECS: u64 = 300;

// layer: T2 — the Windows fence tests spawn real PowerShell children (cfg(windows) gated).
/// `PowerShell` — execute a native PowerShell command (Windows only).
///
/// The run is tracked as a foreground task row keyed by the model-side tool
/// call id, so `task.detach` fires the release the same way it does for the
/// Bash tool.
pub struct PowerShellTool {
    /// The session-scoped task manager backing the foreground task rows.
    tasks: Arc<TaskManager>,
    /// The owning agent's id — the `dispatcher` stamped on every task row the
    /// tool registers.
    agent_id: String,
    /// The session id stamped on task rows.
    session_id: String,
    /// The process provider every command executes through (zero-IO T13a).
    process: Arc<dyn DynOsProcess>,
    /// The session's workDir used when the model omits `cwd`.
    default_cwd: Option<PathBuf>,
    /// The command-fence policy inputs (P-006 M1) — the same bundle the Bash
    /// tool holds. `None` for every tool built without
    /// [`PowerShellTool::with_command_fence`] — such a tool never fences.
    fence: Option<CommandFenceInputs>,
}

impl PowerShellTool {
    /// Create the tool bound to the session-scoped task manager.
    ///
    /// `process` is the injected process provider; `default_cwd` is the
    /// session's workDir — the directory the command runs in when the model
    /// omits `cwd` (the same effectiveCwd rule the Bash tool applies).
    pub fn new(
        tasks: Arc<TaskManager>,
        agent_id: String,
        session_id: String,
        process: Arc<dyn DynOsProcess>,
        default_cwd: Option<PathBuf>,
    ) -> Self {
        Self {
            tasks,
            agent_id,
            session_id,
            process,
            default_cwd,
            fence: None,
        }
    }

    /// Attach the command-fence policy inputs (P-006 M1) — the same inputs
    /// and the same decision as the Bash tool's foreground run (the agent's
    /// permission mode, the session sandbox, the `[command-fence]` section).
    /// Attaching them changes nothing until the fence is switched on.
    pub fn with_command_fence(
        mut self,
        permission_manager: Arc<crate::permission::PermissionManager>,
        workspace: Arc<crate::tools::WorkspacePaths>,
        config: Option<Arc<CommandFenceConfig>>,
    ) -> Self {
        self.fence = Some(CommandFenceInputs {
            permission_manager,
            workspace,
            config,
        });
        self
    }

    /// The fence decision for one run — the shared
    /// [`CommandFenceInputs::command_fence`] delegation.
    fn command_fence(&self) -> Option<mirri_os::fence::CommandFence> {
        // The fence confines the Windows spawn phase only; on a non-Windows
        // host the tool never spawns (the run errors before any ExecOptions
        // exist), so the unused-on-this-host decision is not computed there.
        #[cfg(windows)]
        {
            self.fence.as_ref()?.command_fence().fence
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// Parsed arguments for a single PowerShell invocation: `command` is
/// required; `cwd` and `timeout` follow the Bash foreground semantics.
struct PowerShellInput {
    command: String,
    cwd: Option<PathBuf>,
    timeout: Option<u64>,
}

/// Parse the raw JSON tool input into a [`PowerShellInput`]. Returns `None`
/// when the required `command` argument is missing or not a string.
fn parse_input(input: &serde_json::Value) -> Option<PowerShellInput> {
    Some(PowerShellInput {
        command: input.get("command")?.as_str()?.to_string(),
        cwd: input
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from),
        timeout: input.get("timeout").and_then(serde_json::Value::as_u64),
    })
}

/// Build the `-Command` payload: encoding prelude + user command + exit-code
/// bridge (ADR-WO3-3).
///
/// - Encoding: `[Console]::OutputEncoding` and `$OutputEncoding` are forced
///   to UTF-8 so both the decoded output and the re-encoded input are UTF-8.
/// - Exit codes: the user command runs inside `& { ... }`; `$LASTEXITCODE`
///   (native commands) propagates verbatim, a cmdlet non-terminating error
///   (a bare `-not $?`) maps to exit 1, and anything else exits 0. A user
///   `exit N` terminates the process before the wrapper, with the same
///   honest outcome. A terminating error (`throw`, `-ErrorAction Stop`)
///   makes PowerShell itself exit nonzero, skipping the wrapper — also
///   correct.
///
/// Pure string construction, so the shape is testable on any host.
#[cfg(any(windows, test))]
pub(crate) fn build_ps_command_payload(user_command: &str) -> String {
    format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
         $OutputEncoding=[Text.Encoding]::UTF8; \
         & {{ {user_command} }}; \
         if ($LASTEXITCODE -ne $null) {{ exit $LASTEXITCODE }} \
         elseif (-not $?) {{ exit 1 }} else {{ exit 0 }}"
    )
}

impl Tool for PowerShellTool {
    fn name(&self) -> &str {
        "PowerShell"
    }

    fn description(&self) -> &str {
        "Execute a PowerShell command and return its stdout and stderr as plain \
         text, with a status line for failures and timeouts. Use PowerShell \
         syntax (cmdlets, pipes, $variables); stderr is the main signal for \
         cmdlet failures — check it when a command does not do what you \
         expected. The command runs in the session's working directory unless \
         'cwd' is given; 'timeout' is in seconds (default 60, max 300 — \
         clamped). Runs in the foreground only: use the Bash tool's \
         run_in_background for long-running tasks.\n\n\
         Translate these shell idioms to the dedicated tool instead — plain \
         shell file access is not the supported path:\n\
         - `Get-Content` / `Get-Content -TotalCount` / `Select-Object -Skip` \
         on a known file -> `Read` (with `path`, optional `offset` and `limit`)\n\
         - `Select-String` to search file contents -> `Grep`\n\
         - `Get-ChildItem -Recurse` to locate files by name pattern -> `Glob`\n\
         - `Set-Content` / `Out-File` / `Add-Content` to create a file -> `Write`\n\
         - `(Get-Content ...) -replace ... | Set-Content` to change a file -> `StrReplace`\n\
         \n\
         The dedicated tools resolve paths through the workspace access policy, \
         cap their output, and render in the per-tool approval UI — that is why \
         they are worth reaching for whenever one fits.\n\n\
         Long output is safe: the model-visible view is capped (head + tail windows \
         with an elision notice), the output is saved to a per-command log (when the \
         command produced output; the retained tail when it overflows the in-memory \
         cap — the elision notice states which), and the result carries the task id \
         + log path to page through it. Redirect to a file and inspect it \
         (Read/Grep) when you need to find something."
    }

    fn parameters(&self) -> &serde_json::Value {
        static SCHEMA: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The PowerShell command to execute."
                    },
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 300,
                        "description": "Timeout in seconds. Defaults to 60, maximum 300; values above 300 are clamped to 300. The command is killed when the timeout fires."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Working directory for the command. Defaults to the session's working directory."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            })
        })
    }

    fn resolve_execution(&self, input: serde_json::Value) -> EngineResult<ToolExecution> {
        let Some(input) = parse_input(&input) else {
            return Ok(tool_execution_error(
                "PowerShell requires a string 'command' argument",
            ));
        };
        // Foreground-only: the Bash foreground timeout semantics (default 60,
        // clamped to 300).
        let timeout_secs = input
            .timeout
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);
        // The model-supplied `cwd` wins; otherwise the session's workDir.
        let cwd = input.cwd.clone().or_else(|| self.default_cwd.clone());

        let plan = ExecutionPlan {
            accesses: vec![ToolAccess {
                // A shell command can touch anything — treat it as
                // conflicting with every other tool call in the batch.
                kind: AccessKind::All,
                path: None,
                operation: AccessOperation::ReadWrite,
            }],
            display: ToolInputDisplay::Command {
                command: input.command.clone(),
                // SDR-009 decision 3: the effective directory the command
                // runs in (the same value handed to the spawn) is part of
                // "what happens" the user approves.
                cwd: cwd.as_ref().map(|p| p.display().to_string()),
                // PowerShell has no engine-side danger vocabulary: the
                // classifier reads POSIX shell shapes (`sudo`, `rm -rf`),
                // so a PowerShell script never gets a fabricated fact.
                danger: None,
            },
            approval_rule: "PowerShell".to_string(),
            stop_batch_after_this: false,
        };

        let process = Arc::clone(&self.process);
        let tasks = Arc::clone(&self.tasks);
        let session_id = self.session_id.clone();
        let agent_id = self.agent_id.clone();
        let command = input.command;
        // The same decision as the Bash foreground run (P-006 M1 Task 3),
        // resolved once at dispatch.
        let fence = self.command_fence();
        let fenced = fence.is_some();
        Ok(ToolExecution::Runnable {
            plan,
            execute: Box::new(move |ctx| {
                let run = run_foreground(RunForegroundInputs {
                    process,
                    command,
                    cwd,
                    timeout_secs: Some(timeout_secs),
                    cancel: ctx.cancel,
                    progress: ctx.progress,
                    tasks,
                    session_id,
                    agent_id,
                    tool_call_id: ctx.tool_call_id,
                    fence,
                });
                // P-006 M1: a FENCED run that failed closes with the same
                // conditional remedy line the Bash faces use (the fence
                // denial is indistinguishable from an ordinary failure).
                Box::pin(async move {
                    let mut result = run.await;
                    if fenced && result.is_error {
                        crate::shell_command::append_fenced_failure_marker(&mut result);
                    }
                    result
                }) as crate::tool::ToolFuture
            }),
        })
    }
}

/// Parameter object for `run_foreground` — one argument instead of 10.
struct RunForegroundInputs {
    pub process: Arc<dyn DynOsProcess>,
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub timeout_secs: Option<u64>,
    pub cancel: CancelToken,
    pub progress: ToolProgressHandle,
    pub tasks: Arc<TaskManager>,
    pub session_id: String,
    pub agent_id: String,
    pub tool_call_id: String,
    /// The fence the dispatch resolved (`None` when the policy is dark or the
    /// mode does not fence).
    pub fence: Option<mirri_os::fence::CommandFence>,
}

/// Run one PowerShell command as a registered, detachable foreground task.
///
/// The task row is keyed by the model-side tool call id (B7 D-3 parity with
/// the Bash tool), so `task.detach` addresses it; the row settles through
/// the same transitions the Bash foreground runner applies:
///
/// - **Natural exit** → `Completed{exit_code}` with the accumulated output
///   appended, and the ToolResult is the captured text plus the status
///   line (exit 0 with no output → the success placeholder).
/// - **Turn cancel** → the child is killed and the row settles `Stopped`.
/// - **Foreground timeout** → per the Bash foreground semantics the run
///   would convert to background (ADR-4); this first version instead
///   kills the child and settles `Failed` with the timeout reason,
///   because the PS path has no background re-arm wiring — converting is
///   ROADMAP work with PS background support.
/// - **Spawn failure / PowerShell resolution failure** → the row settles
///   `Failed` and the ToolResult is the execution-error spelling
///   (ADR-WO3-5: resolution failures surface at execution time, the tool
///   stays registered).
// The context parameters (process, cwd, timeout, cancel, progress) feed only
// the Windows spawn-and-run phase; the non-Windows fallback ignores them.
#[cfg_attr(not(windows), allow(unused_variables))]
async fn run_foreground(inputs: RunForegroundInputs) -> ToolResult {
    let RunForegroundInputs {
        process,
        command,
        cwd,
        timeout_secs,
        cancel,
        progress,
        tasks,
        session_id,
        agent_id,
        tool_call_id,
        fence,
    } = inputs;
    let description: String = {
        let preview: String = command.chars().take(60).collect();
        if command.chars().count() > 60 {
            format!("PowerShell: {preview}…")
        } else {
            format!("PowerShell: {preview}")
        }
    };
    let reg = tasks.register_foreground(
        TaskKind::Process {
            command: Some(command.clone()),
            dispatcher: Some(agent_id),
        },
        description,
        session_id,
        Some(tool_call_id),
    );
    let task_id = reg.task_id.clone();

    // The spawn and run phase is Windows-only; the non-Windows branch below
    // keeps the tool registered-but-errored honest (registration itself is
    // #[cfg(windows)], so this spelling is unreachable in practice — it
    // exists so the runner compiles and stays type-checked on every host).
    #[cfg(windows)]
    {
        return run_windows_shell(RunWindowsShellInputs {
            process,
            task_id,
            command,
            cwd,
            timeout_secs,
            cancel,
            progress,
            tasks: &tasks,
            fence,
        })
        .await;
    }

    #[cfg(not(windows))]
    {
        let message = "The PowerShell tool is only available on Windows.".to_string();
        tasks.fail(&task_id, format!("PowerShell tool: {message}"));
        ToolResult::error(message)
    }
}

/// Parameter object for `run_windows_shell` — one argument instead of 8.
#[cfg(windows)]
struct RunWindowsShellInputs<'a> {
    pub process: Arc<dyn DynOsProcess>,
    pub task_id: String,
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub timeout_secs: Option<u64>,
    pub cancel: CancelToken,
    pub progress: ToolProgressHandle,
    pub tasks: &'a TaskManager,
    /// The fence resolved at dispatch.
    pub fence: Option<mirri_os::fence::CommandFence>,
}

/// The Windows spawn-and-run phase of [`run_foreground`]: resolves the
/// PowerShell executable, builds the argv, rides the shared execution
/// skeleton, and settles the registered task row.
///
/// `Ok` and failure outcomes (timeout, spawn failure, resolution failure)
/// settle the row the same way [`run_foreground`]'s doc describes; a
/// resolution failure converts into the caller's execution-error spelling.
#[cfg(windows)]
async fn run_windows_shell(inputs: RunWindowsShellInputs<'_>) -> ToolResult {
    let RunWindowsShellInputs {
        process,
        task_id,
        command,
        cwd,
        timeout_secs,
        cancel,
        progress,
        tasks,
        fence,
    } = inputs;
    // Resolution failures surface at execution time (ADR-WO3-5): the tool
    // stays registered; the model sees the actionable error and can switch
    // to the Bash tool.
    let shell = match mirri_os::shell::powershell_exe_for_tool() {
        Ok(shell) => shell,
        Err(error) => {
            tasks.fail(&task_id, format!("PowerShell tool: {error}"));
            return ToolResult::error(format!("PowerShell tool: {error}"));
        }
    };

    let payload = build_ps_command_payload(&command);
    let argv: [&str; 6] = [
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &payload,
    ];
    let opts = ExecOptions {
        cwd,
        env: bash::noninteractive_env(),
        env_remove: Vec::new(),
        timeout_ms: timeout_secs.map(|secs| secs * 1000),
        fence,
    };

    let (exit_code, stdout, stderr, end_state) =
        match bash::run_external_command(RunExternalCommandInputs {
            process: process.as_ref(),
            program: &shell,
            argv: &argv,
            opts: &opts,
            timeout: timeout_secs.map(Duration::from_secs),
            cancel: Some(&cancel),
            progress: Some(&progress),
            fingerprint_sink: None,
            output_sink: None,
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                tasks.fail(&task_id, format!("PowerShell failed to execute: {error}"));
                return ToolResult::error(format!("PowerShell failed to execute: {error}"));
            }
        };

    if end_state == bash::ExternalEndState::TimedOut {
        // The Bash foreground semantics convert a timed-out run to a
        // background task (ADR-4); this first PS version cannot re-arm a
        // background deadline, so the child was killed by the skeleton and
        // the row settles Failed with the timeout reason. PS background
        // support is ROADMAP work.
        let timeout_secs = timeout_secs.unwrap_or(0);
        tasks.fail(&task_id, format!("command timed out after {timeout_secs}s"));
        return ToolResult::error(format!("command timed out after {timeout_secs}s"));
    }
    if stderr == "command cancelled" {
        // The cancel sentinel from the shared skeleton (a fired cancel
        // token killed the child): settle the row Stopped through the task
        // manager's stop path — the same mechanism the Bash foreground
        // runner's cancel arm uses — instead of Completed{-1}.
        tasks.stop(&task_id);
        return bash::format_external_result(-1, stderr, None);
    }
    // US-OC1: the two stream appends both mirror to the same log, so the
    // handle must report the log's FINAL size. The later append wins: its
    // probe already covers stdout's bytes, whereas stdout's own outcome
    // predates the stderr write. (Both appends still run — each stream rides
    // the log.) When stderr is empty its append returns early with `None`, so
    // falling back to stdout's outcome is then exactly the final one. The
    // handle exists only when at least one append really landed.
    let stdout_outcome = tasks.append_output(&task_id, &stdout);
    let stderr_outcome = tasks.append_output(&task_id, &stderr);
    let outcome = stderr_outcome.or(stdout_outcome);
    tasks.complete(&task_id, exit_code);
    // US-OC2: the merged capture is bounded exactly like Bash's — the view
    // applies first, then the formatter closes it with the status line and
    // (non-empty results only) the retrieval handle.
    // The handle rule lives on the shared side (`settled_handle`: persisted
    // bytes must be non-zero, the same gate Bash applies) so the two
    // runners cannot drift on when a read-back may be promised.
    let handle = bash::settled_handle(&task_id, outcome.as_ref());
    let merged =
        bash::bounded_view(&merge_streams(&stdout, &stderr)).with_handle(handle.as_deref());
    bash::format_external_result(exit_code, merged, handle.as_deref())
}

/// Join separately captured stdout/stderr (the shared skeleton reads them
/// apart): stdout, then stderr, newline-separated when both are non-empty.
#[cfg(windows)]
fn merge_streams(stdout: &str, stderr: &str) -> String {
    match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) if !stdout.ends_with('\n') => format!("{stdout}\n{stderr}"),
        _ => format!("{stdout}{stderr}"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn should_keep_the_powershell_environment_unchanged() {
        // PowerShell keeps the original `noninteractive_env()` — no removal set.
        let env = crate::tools::bash::noninteractive_env();
        assert_eq!(env.get("NO_COLOR").map(String::as_str), Some("1"));
        assert_eq!(env.get("TERM").map(String::as_str), Some("dumb"));
        assert!(env.contains_key("GIT_TERMINAL_PROMPT"));
        assert!(env.keys().all(|k| matches!(
            k.as_str(),
            "NO_COLOR" | "TERM" | "GIT_TERMINAL_PROMPT" | "SHELL"
        )));
    }

    use super::{PowerShellTool, build_ps_command_payload};
    use crate::task::TaskManager;
    use crate::tool::Tool;
    use std::sync::Arc;

    fn test_tool() -> PowerShellTool {
        PowerShellTool::new(
            Arc::new(TaskManager::new()),
            "agent-main".to_string(),
            "session-1".to_string(),
            Arc::new(mirri_os::LocalProcess::new()),
            None,
        )
    }

    #[test]
    fn should_name_the_powershell_to_dedicated_tool_mapping_in_the_description() {
        let tool = test_tool();
        let description = tool.description();
        for needle in [
            "`Get-Content`",
            "-> `Read`",
            "-> `Grep`",
            "-> `Glob`",
            "-> `Write`",
            "-> `StrReplace`",
        ] {
            assert!(
                description.contains(needle),
                "description must contain {needle:?}: {description}"
            );
        }
        assert!(
            description.contains("`path`")
                && description.contains("`offset`")
                && description.contains("`limit`"),
            "the Read replacement must teach path/offset/limit: {description}"
        );
    }

    #[test]
    fn should_state_the_output_contract_in_the_powershell_description() {
        // Given the PowerShell tool description
        let tool = test_tool();
        let description = tool.description();
        // Then it states the bounded view, retention, and the handle — but
        // not the truncating-pipe prohibition: PS pipe exit-code semantics
        // differ (`$LASTEXITCODE` belongs to the native command), so the
        // `hides the real exit code` reason does not hold there.
        assert!(
            description.contains("model-visible view is capped"),
            "the bounded-view promise must be stated: {description}"
        );
        assert!(
            description.contains("saved to a per-command log"),
            "the retention promise must be stated: {description}"
        );
        assert!(
            description.contains("the result carries the task id"),
            "the retrieval handle must be stated: {description}"
        );
        assert!(
            !description.contains("Never pipe"),
            "the Unix truncating-pipe prohibition must not be stated: {description}"
        );
    }

    /// Given a user command, when the -Command payload is built, then it
    /// opens with the UTF-8 encoding prelude, runs the command inside the
    /// `& { ... }` invocation operator, and closes with the exit-code
    /// bridge ($LASTEXITCODE verbatim, `-not $?` → 1, else 0).
    #[test]
    fn should_wrap_the_user_command_with_encoding_prelude_and_exit_code_bridge() {
        let payload = build_ps_command_payload("Write-Output hi");
        assert!(payload.starts_with("[Console]::OutputEncoding=[Text.Encoding]::UTF8;"));
        assert!(payload.contains("$OutputEncoding=[Text.Encoding]::UTF8;"));
        assert!(payload.contains("& { Write-Output hi };"));
        assert!(payload.contains("if ($LASTEXITCODE -ne $null) { exit $LASTEXITCODE }"));
        assert!(payload.contains("elseif (-not $?) { exit 1 } else { exit 0 }"));
    }

    /// P-006 M1 Task 3: the PowerShell face fences on the same matrix as the
    /// Bash face. Windows-only (the tool spawns only there); macOS hosts get
    /// the compile-level proof only — M2 owns the Windows-runtime acceptance.
    #[cfg(windows)]
    mod fence_tests {
        use super::*;
        use crate::permission::{PermissionManager, PermissionMode};
        use crate::tools::WorkspacePaths;
        use std::path::PathBuf;

        const FENCE_FLAG: &str = "MIRRI_COMMAND_FENCE";

        fn fenced_ps_tool(mode: PermissionMode, workspace: Arc<WorkspacePaths>) -> PowerShellTool {
            let permission_manager = Arc::new(PermissionManager::new(mode, vec![]));
            PowerShellTool::new(
                Arc::new(TaskManager::new()),
                "agent-test".to_string(),
                "session-test".to_string(),
                Arc::new(mirri_os::LocalProcess::new()),
                Some(workspace.root().to_path_buf()),
            )
            .with_command_fence(permission_manager, workspace, None)
        }

        /// A scratch directory guaranteed OUTSIDE every allow root: under
        /// the crate's own target dir (the OS temp tree is always allowed).
        fn outside_scratch_dir(name: &str) -> PathBuf {
            let dir = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("target")
                .join("test-fence-outside-powershell")
                .join(format!("{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create outside scratch dir");
            dir
        }

        async fn run_ps(tool: &PowerShellTool, command: String) -> crate::tool::ToolResult {
            let execution = tool
                .resolve_execution(serde_json::json!({ "command": command }))
                .expect("resolve");
            match execution {
                crate::tool::ToolExecution::Runnable { execute, .. } => {
                    execute(crate::tool::ExecutableToolContext {
                        approval_metadata: None,
                        wait_registry: None,
                        turn_id: "test-turn".to_string(),
                        tool_call_id: "test-call".to_string(),
                        cancel: crate::cancel::CancelToken::new(),
                        progress: crate::tool::ToolProgressHandle::default(),
                        turn_origin: Default::default(),
                        turn_scope: None,
                    })
                    .await
                }
                crate::tool::ToolExecution::Error(error) => {
                    crate::tool::ToolResult::error(error.message)
                }
            }
        }

        /// Given a yolo-mode session with the fence flag opted in, when the
        /// PowerShell tool writes outside the workspace root, then the run
        /// fails and the file never appears — the PS face is confined by the
        /// same policy as Bash.
        #[tokio::test]
        async fn should_fail_the_outside_write_when_yolo_and_fenced() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("yolo-deny").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_ps_tool(PermissionMode::Yolo, workspace);

            // When
            let result = run_ps(
                &tool,
                format!("Set-Content -Path '{}' -Value 'x'", target.display()),
            )
            .await;

            // Then
            assert!(result.is_error, "the denied write must fail: {result:?}");
            assert!(!target.exists(), "the outside file must not be created");
        }

        /// Given a yolo session and no fence flag, when the PowerShell tool
        /// writes outside the workspace, then the write lands — the control
        /// proving the denial above is the fence's doing.
        #[tokio::test]
        async fn should_not_fence_when_the_flag_is_absent() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("flag-absent").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_ps_tool(PermissionMode::Yolo, workspace);

            // When
            let result = run_ps(
                &tool,
                format!("Set-Content -Path '{}' -Value 'x'", target.display()),
            )
            .await;

            // Then
            assert!(
                !result.is_error,
                "without the flag nothing may be fenced: {result:?}"
            );
            assert!(target.exists(), "the unfenced outside write must land");
            let _ = std::fs::remove_file(&target);
        }

        /// Given an auto-mode session with the fence flag on, when the
        /// PowerShell tool writes outside the workspace, then the write
        /// lands — auto is the no-fence mode on every face.
        #[tokio::test]
        async fn should_allow_the_outside_write_when_auto_and_fenced_flag_on() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("auto-allowed").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_ps_tool(PermissionMode::Auto, workspace);

            // When
            let result = run_ps(
                &tool,
                format!("Set-Content -Path '{}' -Value 'x'", target.display()),
            )
            .await;

            // Then
            assert!(!result.is_error, "auto mode must stay unfenced: {result:?}");
            assert!(target.exists(), "the outside write must land in auto mode");
            let _ = std::fs::remove_file(&target);
        }
    }
}
