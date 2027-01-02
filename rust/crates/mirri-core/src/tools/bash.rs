//! `BashTool` — the model's shell command runner.
//!
//! Executes a command through the shell (`sh -c` on Unix, `cmd /C` on
//! Windows) via the [`OsProcess`](mirri_os::process::OsProcess) abstraction. The command runs in the
//! session's working directory unless `cwd` is given, and is capped by an
//! optional timeout (seconds; foreground default 60 / max 300 — clamped;
//! background default 600 / max 86400 — over-cap rejected). A foreground
//! command that hits its timeout is NOT killed — it is moved to a background
//! task (ADR-4) that re-arms the background timeout and kills the process
//! group only if that second deadline elapses (SIGTERM, then SIGKILL after
//! 5s), settling the task as failed with the timeout reason (results
//! are plain text, never a JSON envelope).
//!
//! Commands run with a non-interactive environment (`NO_COLOR=1`,
//! `TERM=dumb`, `GIT_TERMINAL_PROMPT=0`, parent `SHELL` preserved) and a
//! closed stdin, so tools like `git` and `cat` fail fast or see EOF instead
//! of hanging on a prompt. Foreground runs also observe the turn's cancel
//! token: cancellation kills the process group.
//!
//! Every foreground run is registered as a **foreground task** (B7 D-3,
//! `detached=false`, keyed by the model-side tool call id) whose release
//! permit a `task.detach` fires: the run then returns the
//! moved-to-background result while the still-running child hands over to a
//! background continuation that settles the task
//! ([`TaskManager::settle_background_run`]). A timed-out foreground run
//! converts the same way (ADR-4) instead of being killed; only a turn-cancelled
//! foreground run is killed (D-4), and its task row settles — never a dangling
//! `Running` row.
//!
//! With `run_in_background: true` the command is tracked as a session
//! background task via [`TaskManager`] (optionally labelled with
//! `description`, and exempt from timeouts with `disable_timeout: true`) and
//! the call returns its task id immediately instead of waiting for the
//! command to finish.
//!
//! Every background task falls under the global lifetime ceiling
//! (US14.4): `disable_timeout` removes the per-run deadline only, not the
//! age-based ceiling. `exempt_lifetime: true` lifts the ceiling for that
//! one task — once per task, never appendable (a longer-lived need means
//! re-dispatching the work).

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mirri_os::{DynChildProcess, DynOsProcess, ExecOptions, ProcessFingerprint, probe_process};
use tokio::sync::mpsc;

use crate::cancel::CancelToken;
use crate::error::EngineResult;
use crate::shell_command::{ShellChunk, pump_stream};
use crate::task::{AppendOutcome, ForegroundReleaseReason, TaskKind, TaskManager};
use crate::tool::{
    AccessKind, AccessOperation, ExecutableToolContext, ExecutionPlan, Tool, ToolAccess,
    ToolExecution, ToolFuture, ToolInputDisplay, ToolOutput, ToolProgressHandle, ToolResult,
    ToolUpdate, ToolUpdateKind,
};
use crate::tools::fence_policy::CommandFenceInputs;
use crate::tools::tool_execution_error;

/// Default command timeout when the model does not specify one (seconds).
const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// Maximum allowed command timeout (seconds). Values above this are clamped.
const MAX_TIMEOUT_SECS: u64 = 300;

/// Default background task timeout when the model does not specify one
/// (seconds) — TS parity (`DEFAULT_BACKGROUND_TIMEOUT_S = 10 * 60`).
const DEFAULT_BACKGROUND_TIMEOUT_SECS: u64 = 10 * 60;

/// Maximum allowed background task timeout (seconds). Values above this are
/// rejected — TS parity (`MAX_BACKGROUND_TIMEOUT_S = 24 * 60 * 60`; the TS
/// schema rejects rather than clamps).
const MAX_BACKGROUND_TIMEOUT_SECS: u64 = 24 * 60 * 60;

// layer: T2 — the fence tests spawn real `sh` children; the rest of the module's cases use injected process doubles.
/// `Bash` — execute a shell command and capture its output.
///
/// Background runs are tracked through the session-scoped [`TaskManager`] so
/// `TaskList` / `TaskOutput` / `TaskStop` can observe them.
pub struct BashTool {
    /// The session-scoped task manager backing background runs.
    tasks: Arc<TaskManager>,
    /// The owning agent's id — stamped as the `dispatcher` of every task
    /// the tool registers, so a subagent-started background bash task's
    /// completion notification routes back to that subagent (not the
    /// session's main agent).
    agent_id: String,
    /// The session id stamped on background tasks.
    session_id: String,
    /// The process provider every command executes through (zero-IO T13a).
    process: Arc<dyn DynOsProcess>,
    /// The session's workDir used when the model omits `cwd`
    /// (TS parity: `effectiveCwd = args.cwd ?? this.cwd`, bash.ts:322).
    default_cwd: Option<PathBuf>,
    /// `[bash] env_allowlist`: names exempt from the credential filter.
    env_allowlist: Vec<String>,
    /// The command-fence policy inputs (P-006 M1). `None` for every tool
    /// built without [`BashTool::with_command_fence`] (legacy hosts, unit
    /// tests) — such a tool never fences.
    fence: Option<CommandFenceInputs>,
}

impl BashTool {
    /// Create the tool bound to the session-scoped task manager.
    /// `process` is the injected process provider (the engine default is the
    /// local one). `default_cwd` is the session's workDir — the directory the
    /// command runs in when the model omits `cwd` (audit P0-1).
    pub fn new(
        tasks: Arc<TaskManager>,
        agent_id: String,
        session_id: String,
        process: Arc<dyn DynOsProcess>,
        env_allowlist: Vec<String>,
        default_cwd: Option<PathBuf>,
    ) -> Self {
        Self {
            tasks,
            agent_id,
            session_id,
            process,
            default_cwd,
            env_allowlist,
            fence: None,
        }
    }

    /// Attach the command-fence policy inputs (P-006 M1).
    ///
    /// The tool resolves the fence per run through the shared
    /// [`CommandFenceInputs::command_fence`](crate::tools::fence_policy::CommandFenceInputs::command_fence);
    /// attaching them changes nothing until the fence is switched on (the
    /// `[command-fence]` section or the `MIRRI_COMMAND_FENCE` env flag).
    pub fn with_command_fence(
        mut self,
        permission_manager: Arc<crate::permission::PermissionManager>,
        workspace: Arc<crate::tools::WorkspacePaths>,
        config: Option<Arc<crate::config::CommandFenceConfig>>,
    ) -> Self {
        self.fence = Some(CommandFenceInputs {
            permission_manager,
            workspace,
            config,
        });
        self
    }

    /// The fence decision for one run — the shared
    /// [`CommandFenceInputs::command_fence`] delegation (P-006 M1: the
    /// decision was lifted out of this tool so every command face makes the
    /// same one).
    fn command_fence(&self) -> Option<mirri_os::fence::CommandFence> {
        self.fence.as_ref()?.command_fence().fence
    }

    /// Attach the auto-bypass telemetry seam and the conditional
    /// fenced-failure marker to a command face's execution closure.
    ///
    /// - **Auto-bypass (P-006 M1)**: an auto-mode run with the fence enabled
    ///   is admitted unconfined by decision — its result carries the
    ///   telemetry marker on the note (hashed command, never the text), which
    ///   the turn flow completes and emits.
    /// - **Conditional failure marker**: a FENCED run that failed is most
    ///   likely an ordinary failure (a compile error, an exit-1 grep); the
    ///   fence denial cannot be told apart at this layer, so the marker is
    ///   conditional and names the remedy only as a possibility.
    ///
    /// [`FENCED_FAILURE_MARKER`]: crate::shell_command::FENCED_FAILURE_MARKER
    fn boxed_face<E>(
        &self,
        execute: E,
        command: &str,
    ) -> Box<dyn FnOnce(ExecutableToolContext) -> ToolFuture + Send>
    where
        E: FnOnce(ExecutableToolContext) -> ToolFuture + Send + 'static,
    {
        let fence = self.command_fence();
        let auto_bypassed = self
            .fence
            .as_ref()
            .is_some_and(|inputs| inputs.command_fence().auto_bypassed);
        let command = command.to_string();
        Box::new(move |ctx| {
            let run = execute(ctx);
            Box::pin(async move {
                let mut result = run.await;
                if fence.is_some() && result.is_error {
                    crate::shell_command::append_fenced_failure_marker(&mut result);
                }
                if auto_bypassed {
                    let suffix = crate::turn_flow::command_fence_telemetry::auto_bypass_note_suffix(
                        crate::turn_flow::command_fence_telemetry::command_hash(&command),
                    );
                    match result.note.as_mut() {
                        Some(note) if !note.is_empty() => {
                            note.push(' ');
                            note.push_str(&suffix);
                        }
                        _ => result.note = Some(suffix),
                    }
                }
                result
            }) as ToolFuture
        })
    }
}

/// Parsed arguments for a single Bash invocation.
///
/// Mirrors the TS `BashInput` schema: `command` is required; `cwd`, `timeout`
/// and `description` are strings/numbers; `run_in_background` and
/// `disable_timeout` are booleans.
pub struct BashInput {
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub timeout: Option<u64>,
    pub run_in_background: Option<bool>,
    pub disable_timeout: Option<bool>,
    /// Exempt this one task from the lifetime ceiling (US14.4). Once per
    /// task, never appendable — a longer-lived need means re-dispatching.
    pub exempt_lifetime: Option<bool>,
    pub description: Option<String>,
}

/// Parse the raw JSON tool input into a [`BashInput`]. Returns `None` when
/// the required `command` argument is missing.
fn parse_input(input: &serde_json::Value) -> Option<BashInput> {
    Some(BashInput {
        command: input.get("command")?.as_str()?.to_string(),
        cwd: input
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from),
        timeout: input.get("timeout").and_then(serde_json::Value::as_u64),
        run_in_background: input
            .get("run_in_background")
            .and_then(serde_json::Value::as_bool),
        disable_timeout: input
            .get("disable_timeout")
            .and_then(serde_json::Value::as_bool),
        exempt_lifetime: input
            .get("exempt_lifetime")
            .and_then(serde_json::Value::as_bool),
        description: input
            .get("description")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    })
}

impl Tool for BashTool {
    fn name(&self) -> &str {
        "Bash"
    }

    fn description(&self) -> &str {
        "Execute a shell command and return its stdout and stderr as plain \
         text, with a status line for failures and timeouts. \
         The command runs in the session's working directory unless 'cwd' is given. \
         When another directory is needed, pass the 'cwd' parameter instead of prefixing the command with `cd` — the parameter is the entry point the workspace boundary and authorization rules can see. \
         'timeout' is in seconds (foreground: default 60, max 300 — clamped; \
         background: default 600, max 86400 — over-cap rejected); a foreground \
         command that hits its timeout is moved to the background instead of being \
         killed, and you will be automatically notified when it completes. Commands run non-interactively \
         (closed stdin, no color or prompts). Set 'run_in_background' to true to \
         start the command as a background task and return its task id \
         immediately; a background task's output lands incrementally — poll the \
         running task's latest tail with TaskOutput at any time instead of waiting \
         for completion. 'disable_timeout' removes the timeout (the background task \
         is still bounded by the global lifetime ceiling unless 'exempt_lifetime' \
         exempts it), and 'description' labels the background task. \
         Credentials-bearing environment variables are filtered from command environments; allowlist via config if a build genuinely needs one.\n\n\
         Translate these shell idioms to the dedicated tool instead — plain \
         shell file access is not the supported path:\n\
         - `cat` / `head` / `tail` on a known file -> `Read`\n\
         - `sed -n 'A,Bp'` to view lines A..B of a known file -> `Read` with \
         `path`, `offset`: A, `limit`: B-A+1\n\
         - `grep` / `rg` to search file contents -> `Grep` (add context lines \
         with -A/-B/-C there instead of piping)\n\
         - `find` / recursive `ls` to locate files by name pattern -> `Glob`\n\
         - `sed -i` / `awk -i inplace` to change a file -> `StrReplace`\n\
         - `echo > file` / `cat <<EOF` to create a file -> `Write`\n\
         - `echo` / `printf` to talk to the user -> reply in text\n\
         \n\
         The dedicated tools resolve paths through the workspace access policy, \
         cap their output, and render in the per-tool approval UI — that is why \
         they are worth reaching for whenever one fits.\n\n\
         Long output is safe: the model-visible view is capped (head + tail windows \
         with an elision notice), the output is saved to a per-command log (when the \
         command produced output; the retained tail when it overflows the in-memory \
         cap — the elision notice states which), and the result carries the task id \
         + log path to page through it. Never pipe a command through \
         'tail'/'head'/'sed -n' to save context — that hides the real exit code and \
         makes the pre-pipe output unrecoverable. Redirect to a file and inspect it \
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
                        "description": "The shell command to execute."
                    },
                    "timeout": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 86400,
                        "description": "Timeout in seconds. Foreground: defaults to 60, maximum 300; values above 300 are clamped to 300. Background: defaults to 600, maximum 86400; values above 86400 are rejected. A foreground command that hits its timeout is moved to the background. Ignored when disable_timeout is true."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Working directory for the command. Defaults to the session's working directory."
                    },
                    "run_in_background": {
                        "type": "boolean",
                        "description": "Whether to run the command as a background task. When true, the call returns a task_id immediately instead of waiting for the command to finish."
                    },
                    "disable_timeout": {
                        "type": "boolean",
                        "description": "When true, no timeout is applied to the command. Background tasks still fall under the global lifetime ceiling; use exempt_lifetime to lift that for this one task."
                    },
                    "exempt_lifetime": {
                        "type": "boolean",
                        "description": "When true, this task is exempt from the global lifetime ceiling. Once per task, never appendable — to run longer, start a new task."
                    },
                    "description": {
                        "type": "string",
                        "description": "A short description for the background task; used when run_in_background is true. Defaults to a preview of the command."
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
                "Bash requires a string 'command' argument",
            ));
        };
        let (foreground_timeout_secs, background_rearm_secs) = match effective_timeout_secs(&input)
        {
            EffectiveTimeout::Disabled => (None, None),
            // A foreground run's standalone timeout; the background re-arm
            // defaults to the background semantics (ADR-4: a timed-out
            // foreground run converts and re-arms the background timeout).
            EffectiveTimeout::Foreground(secs) => {
                (Some(secs), Some(DEFAULT_BACKGROUND_TIMEOUT_SECS))
            }
            EffectiveTimeout::Background(secs) => (Some(secs), Some(secs)),
        };
        // The model-supplied `cwd` wins; otherwise the session's workDir
        // (TS parity: `effectiveCwd = args.cwd ?? this.cwd`, bash.ts:322).
        let cwd = input.cwd.clone().or_else(|| self.default_cwd.clone());

        let plan = ExecutionPlan {
            accesses: vec![ToolAccess {
                // A shell command can touch anything — treat it as conflicting
                // with every other tool call in the batch.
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
                // ADR-012 decision 7: the conservative danger fact — present
                // only when the command is definitely destructive, never a
                // claim that an absent fact means "safe".
                danger: crate::permission::command_facet::danger_reason(&input.command)
                    .map(str::to_string),
            },
            approval_rule: format!(
                "Bash({})",
                crate::permission::command_facet::escape_facet(&input.command)
            ),
            stop_batch_after_this: false,
        };

        let BashInput {
            command,
            // Consumed above (merged with the session default).
            cwd: _,
            timeout,
            run_in_background,
            disable_timeout: _,
            // US14.4: a single explicit exemption, once per task — the
            // flag travels to the registration and nothing else. `false`
            // (the default) keeps the task under the ceiling.
            exempt_lifetime: lifetime_exempt,
            description,
        } = input;

        // The auto-bypass telemetry seam (P-006 M1) needs the command digest
        // after the run; `command` itself moves into the runner below.
        let command_for_bypass = command.clone();

        if run_in_background.unwrap_or(false) {
            // Values above the background cap are rejected (TS parity: the
            // schema's superRefine refuses rather than clamps).
            if timeout.is_some_and(|timeout| timeout > MAX_BACKGROUND_TIMEOUT_SECS) {
                return Ok(tool_execution_error(format!(
                    "timeout must be ≤ {MAX_BACKGROUND_TIMEOUT_SECS}s (background)"
                )));
            }
            // Background runs are detached from the turn: they keep their own
            // deadline (unless disabled) but must NOT observe the turn's
            // cancel token.
            let description = description
                .filter(|description| !description.trim().is_empty())
                .unwrap_or_else(|| default_task_description(&command));
            let tasks = Arc::clone(&self.tasks);
            let session_id = self.session_id.clone();
            let process = Arc::clone(&self.process);
            let agent_id = self.agent_id.clone();
            let env_allowlist = self.env_allowlist.clone();
            // The background run consults the same policy as the foreground
            // run, resolved once at dispatch (P-006 M1 Task 3).
            let fence = self.command_fence();
            let execute = move |_ctx| {
                Box::pin(start_background_command(StartBackgroundCommandInputs {
                    process,
                    command,
                    cwd,
                    timeout_secs: foreground_timeout_secs,
                    lifetime_exempt: lifetime_exempt.unwrap_or(false),
                    description,
                    tasks,
                    session_id,
                    dispatcher: agent_id,
                    env_allowlist,
                    fence,
                })) as ToolFuture
            };
            return Ok(ToolExecution::Runnable {
                plan,
                execute: self.boxed_face(execute, &command_for_bypass),
            });
        }

        let process = Arc::clone(&self.process);
        let tasks = Arc::clone(&self.tasks);
        let session_id = self.session_id.clone();
        let agent_id = self.agent_id.clone();
        let env_allowlist = self.env_allowlist.clone();
        let fence = self.command_fence();
        let execute = move |ctx: ExecutableToolContext| {
            // B7 D-3: the foreground run is a registered (detachable)
            // foreground task addressed by the model-side tool call id.
            Box::pin(run_foreground_tracked(RunForegroundTrackedInputs {
                process,
                command,
                cwd,
                foreground_timeout_secs,
                background_rearm_secs,
                lifetime_exempt: lifetime_exempt.unwrap_or(false),
                cancel: ctx.cancel,
                progress: ctx.progress.clone(),
                tasks,
                session_id,
                agent_id,
                tool_call_id: ctx.tool_call_id,
                env_allowlist,
                fence,
            })) as ToolFuture
        };
        Ok(ToolExecution::Runnable {
            plan,
            execute: self.boxed_face(execute, &command_for_bypass),
        })
    }
}

/// The timeout semantics for a Bash request, keyed by run mode.
///
/// `Disabled` → no `tokio::time::timeout` is applied. `Foreground` → the
/// resolved foreground timeout (default [`DEFAULT_TIMEOUT_SECS`], clamped to
/// [`MAX_TIMEOUT_SECS`]). `Background` → the resolved background timeout
/// (default [`DEFAULT_BACKGROUND_TIMEOUT_SECS`], capped at
/// [`MAX_BACKGROUND_TIMEOUT_SECS`] — over-cap values are rejected earlier in
/// `resolve_execution`, so this arm only receives in-range values).
#[derive(Debug, PartialEq, Eq)]
enum EffectiveTimeout {
    Disabled,
    Foreground(u64),
    Background(u64),
}

fn effective_timeout_secs(input: &BashInput) -> EffectiveTimeout {
    if input.disable_timeout.unwrap_or(false) {
        EffectiveTimeout::Disabled
    } else if input.run_in_background.unwrap_or(false) {
        EffectiveTimeout::Background(input.timeout.unwrap_or(DEFAULT_BACKGROUND_TIMEOUT_SECS))
    } else {
        EffectiveTimeout::Foreground(resolve_timeout_secs(input.timeout))
    }
}

/// Resolve the foreground timeout (seconds) from the tool input, applying the
/// default when absent and clamping to [`MAX_TIMEOUT_SECS`].
fn resolve_timeout_secs(timeout: Option<u64>) -> u64 {
    timeout
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS)
}

/// The deadline the background continuation re-arms after a foreground timeout
/// converts the run: the background semantics (`None` = `disable_timeout`, no
/// second deadline — the run may outlive the turn indefinitely).
fn rearmed_deadline(background_rearm_secs: Option<u64>) -> Option<Duration> {
    background_rearm_secs.map(Duration::from_secs)
}

/// Default background task description: a short preview of the command.
fn default_task_description(command: &str) -> String {
    let preview: String = command.chars().take(60).collect();
    if command.chars().count() > 60 {
        format!("Bash: {preview}…")
    } else {
        format!("Bash: {preview}")
    }
}

/// Environment overrides applied to every Bash command so tools like `git`
/// and `node` don't open a pager, hang on a prompt, or colour the captured
/// stream. Mirrors the TS engine: `NO_COLOR=1`, `TERM=dumb`,
/// `GIT_TERMINAL_PROMPT=0` (honouring an explicit ambient value), and the
/// parent's `SHELL` preserved.
#[cfg_attr(not(windows), allow(dead_code))] // PowerShell (Windows) keeps the unfiltered env
pub(crate) fn noninteractive_env() -> HashMap<String, String> {
    managed_env()
}

/// Name fragments (matched case-insensitively) that mark a variable as
/// credential-bearing.
const SENSITIVE_NAME_FRAGMENTS: [&str; 4] = ["KEY", "TOKEN", "SECRET", "PASSWORD"];

/// [`noninteractive_env`] plus the set of inherited variable names to strip.
///
/// Removal set = parent variables whose name looks sensitive, minus the
/// engine-managed injected names, minus the user's `[bash] env_allowlist`.
pub(crate) fn noninteractive_env_with(
    allowlist: &[String],
) -> (HashMap<String, String>, Vec<String>) {
    let env = managed_env();
    let vars: Vec<String> = std::env::vars_os()
        .filter_map(|(name, _)| name.into_string().ok())
        .collect();
    let remove = build_remove_set(&env, &vars, allowlist);
    (env, remove)
}

/// Pure remove-set computation: sensitive names in `vars`, minus names the
/// engine injects (`managed_env`), minus the user allowlist. Callers must not
/// rely on `envs`/`env_remove` call order — the subtraction happens here.
fn build_remove_set(
    managed_env: &HashMap<String, String>,
    vars: &[String],
    allowlist: &[String],
) -> Vec<String> {
    vars.iter()
        .filter(|name| {
            let upper = name.to_uppercase();
            SENSITIVE_NAME_FRAGMENTS.iter().any(|f| upper.contains(f))
        })
        .filter(|name| !managed_env.contains_key(*name) && !allowlist.contains(name))
        .cloned()
        .collect()
}

fn managed_env() -> HashMap<String, String> {
    let git_prompt = std::env::var("GIT_TERMINAL_PROMPT").unwrap_or_else(|_| "0".to_string());
    let mut env = HashMap::new();
    env.insert("NO_COLOR".to_string(), "1".to_string());
    env.insert("TERM".to_string(), "dumb".to_string());
    env.insert("GIT_TERMINAL_PROMPT".to_string(), git_prompt);
    // The parent env is inherited and merged underneath these overrides;
    // preserving SHELL explicitly keeps it stable even if a future caller
    // overrides it.
    if let Ok(shell) = std::env::var("SHELL") {
        env.insert("SHELL".to_string(), shell);
    }
    env
}

/// The result of racing a command against its deadline / cancellation.
enum CommandOutcome {
    /// The command finished (possibly with an error while reading output).
    Finished(anyhow::Result<(i32, String, String)>),
    /// The configured timeout elapsed; the child must be killed.
    TimedOut { timeout_secs: u64 },
    /// The turn's cancel token fired; the child must be killed.
    Cancelled,
}

/// How `run_external_command` ended, beyond the payload itself: whether the
/// real streams were drained to EOF, or the run was cut short by the
/// timeout / cancel race and the returned stderr carries the skeleton's
/// synthetic reason (never stream content).
///
/// The distinction matters only to callers that land output per-chunk
/// (BH4's background runner): on a genuine finish they must NOT re-land the
/// returned payloads (the chunks already did), while the synthetic reason
/// never rode a chunk and must still be appended — by the caller, because
/// the skeleton knows nothing about task rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternalEndState {
    /// The streams were drained to EOF — the returned stdout/stderr are the
    /// real payloads (already forwarded chunk-by-chunk when sinks were
    /// given).
    Streamed,
    /// The timeout fired; the returned stderr is the skeleton's synthetic
    /// `command timed out after {n}s` message.
    TimedOut,
    /// The cancel token fired; the returned stderr is the skeleton's
    /// synthetic `command cancelled` message.
    Cancelled,
}

/// Read one output stream to EOF, forwarding each incrementally-decoded
/// chunk through the progress handle (when given) and the per-chunk
/// output-append sink (when given), while accumulating the raw bytes for
/// the final output.
///
/// UTF-8 characters can straddle read-chunk boundaries; the forwarding keeps
/// a tail of not-yet-valid bytes back until the sequence completes (or the
/// stream ends), so no chunk is ever emitted with a split character. The
/// final conversion errors on genuinely invalid UTF-8 — the same semantics
/// the buffered `read_to_string` path had.
async fn read_and_forward<R: tokio::io::AsyncRead + Unpin>(
    stream: Option<R>,
    kind: ToolUpdateKind,
    progress: Option<ToolProgressHandle>,
    output_sink: Option<(&str, &TaskManager)>,
) -> anyhow::Result<String> {
    use tokio::io::AsyncReadExt;

    let mut all: Vec<u8> = Vec::new();
    let Some(mut stream) = stream else {
        return Ok(String::new());
    };
    let mut buf = [0u8; 8192];
    let mut forwarded = 0usize;
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
        // Forward every byte that is provably part of a complete UTF-8
        // sequence; an incomplete trailing sequence stays pending until the
        // next chunk arrives.
        let unforwarded = &all[forwarded..];
        let valid_up_to = match std::str::from_utf8(unforwarded) {
            Ok(_) => unforwarded.len(),
            Err(error) => error.valid_up_to(),
        };
        if valid_up_to > 0 {
            let chunk = std::str::from_utf8(&unforwarded[..valid_up_to])
                .expect("prefix validated by from_utf8");
            if let Some(progress) = progress.as_ref() {
                progress.send(ToolUpdate {
                    kind,
                    text: Some(chunk.to_string()),
                    percent: None,
                    custom_kind: None,
                    custom_data: None,
                });
            }
            // The per-chunk output-append sink (BH4, B-ADR-15): the
            // directly-backgrounded read path lands every merged chunk on
            // the task row as it arrives — the task's output surface while
            // the run is live, matching the post-detach continuation loops.
            // The foreground paths pass `None` (their output lands through
            // the tool result / detach handover instead).
            if let Some((task_id, tasks)) = output_sink {
                tasks.append_output(task_id, chunk);
            }
            forwarded += valid_up_to;
        }
    }
    Ok(String::from_utf8(all)?)
}

/// Parameter object for `run_shell_command` — one argument instead of 8.
struct RunShellCommandInputs<'a> {
    pub process: &'a dyn DynOsProcess,
    pub command: &'a str,
    pub opts: &'a ExecOptions,
    pub timeout: Option<Duration>,
    pub cancel: Option<&'a CancelToken>,
    pub progress: Option<&'a ToolProgressHandle>,
    pub fingerprint_sink: Option<(&'a str, &'a TaskManager)>,
    pub output_sink: Option<(&'a str, &'a TaskManager)>,
}

/// Execute `command` through the shell, collect output, and apply the timeout
/// and optional cancellation. A thin Bash wrapper over
/// [`run_external_command`]: resolves the shell (Unix `sh`; Windows Git Bash
/// via [`mirri_os::shell::git_bash_for_bash_tool`]) and passes the resolved
/// argv through.
///
/// When `progress` is given, each stdout/stderr chunk is streamed live as a
/// `ToolUpdate` (mirroring the TS engine's foreground `onProcessOutput`:
/// emitter-side, no throttling); the full output is still accumulated for the
/// returned triple. When `output_sink` is given, each merged chunk is also
/// appended to the addressed task row as it arrives (BH4, B-ADR-15 — the
/// directly-backgrounded read path's live-output surface; foreground runs
/// pass `None`).
///
/// Returns `Ok((exit_code, stdout, stderr, end_state))`; `end_state`
/// ([`ExternalEndState`]) says whether the real streams were drained
/// ([`ExternalEndState::Streamed`]) or the run was cut short with a
/// synthetic reason in stderr. When `cancel` is `Some`, a fired cancel
/// token kills the child and returns `exit_code: -1` with the skeleton's
/// "cancelled" message.
// The eight parameters preserve the Bash call sites' shapes (the skeleton is
// extracted verbatim from `run_shell_command`, ADR-WO3-3, and the output
// sink joined per BH4) — the same allowance the tracked runners carry.
async fn run_shell_command(
    inputs: RunShellCommandInputs<'_>,
) -> anyhow::Result<(i32, String, String, ExternalEndState)> {
    let RunShellCommandInputs {
        process,
        command,
        opts,
        timeout,
        cancel,
        progress,
        fingerprint_sink,
        output_sink,
    } = inputs;
    #[cfg(unix)]
    {
        let (shell, shell_flag) = ("sh", "-c");
        run_external_command(RunExternalCommandInputs {
            process,
            program: shell,
            argv: &[shell_flag, command],
            opts,
            timeout,
            cancel,
            progress,
            fingerprint_sink,
            output_sink,
        })
        .await
    }
    #[cfg(windows)]
    {
        let bash = mirri_os::shell::git_bash_for_bash_tool()
            .map_err(|e| anyhow::anyhow!("Bash tool: {e}"))?;
        run_external_command(RunExternalCommandInputs {
            process,
            program: bash.as_str(),
            argv: &["-c", command],
            opts,
            timeout,
            cancel,
            progress,
            fingerprint_sink,
            output_sink,
        })
        .await
    }
}

/// Parameter object for `run_external_command` — one argument instead of 9.
pub(crate) struct RunExternalCommandInputs<'a> {
    pub process: &'a dyn DynOsProcess,
    pub program: &'a str,
    pub argv: &'a [&'a str],
    pub opts: &'a ExecOptions,
    pub timeout: Option<Duration>,
    pub cancel: Option<&'a CancelToken>,
    pub progress: Option<&'a ToolProgressHandle>,
    pub fingerprint_sink: Option<(&'a str, &'a TaskManager)>,
    pub output_sink: Option<(&'a str, &'a TaskManager)>,
}

/// Execute a full external argv and collect output, applying the timeout and
/// optional cancellation — the shared execution skeleton the Bash tool
/// (`run_shell_command`) and the PowerShell tool (WO-3, ADR-WO3-3) both ride.
///
/// Spawns `program` with `argv` through the injected process provider, closes
/// stdin, reads stdout and stderr concurrently (forwarding each chunk through
/// `progress` when given), and races the run against `timeout` / `cancel`:
/// the losing branch's future is dropped, releasing its borrow of the child,
/// so the child can be killed afterwards.
///
/// Returns `Ok((exit_code, stdout, stderr, end_state))`; `end_state`
/// ([`ExternalEndState`]) says whether the real streams were drained
/// ([`ExternalEndState::Streamed`]) or the run was cut short with a
/// synthetic reason in stderr. When `cancel` is `Some`, a fired cancel
/// token kills the child and returns `exit_code: -1` with the skeleton's
/// "cancelled" message.
// The nine parameters preserve the Bash call sites' shapes (the skeleton is
// extracted verbatim from `run_shell_command`, ADR-WO3-3, and the output
// sink joined per BH4) — the same allowance the tracked runners carry.
pub(crate) async fn run_external_command(
    inputs: RunExternalCommandInputs<'_>,
) -> anyhow::Result<(i32, String, String, ExternalEndState)> {
    let RunExternalCommandInputs {
        process,
        program,
        argv,
        opts,
        timeout,
        cancel,
        progress,
        fingerprint_sink,
        output_sink,
    } = inputs;
    let mut child = process.exec(program, argv, opts).await?;

    // Attach the process identity fingerprint to the registered task row
    // while the child is fresh (ADR-012 a) — the background start path's
    // only child-visible point. The current sole call site passes `Some`;
    // `None` is the reserved spelling for future internal callers that
    // have no task row to address.
    if let Some((task_id, tasks)) = fingerprint_sink {
        capture_fingerprint(child.as_ref(), tasks, task_id);
    }

    // Close stdin immediately so interactive commands (`cat`, `read`, python
    // `input()`) see EOF instead of hanging on the never-written pipe. This
    // is the `Stdio::null()`-equivalent within the OsProcess abstraction
    // (which always pipes): taking (and thereby dropping) the handle closes
    // the pipe.
    child.take_stdin();

    // Take the output pipes as owned handles so stdout and stderr are read
    // concurrently. Reading them sequentially risks a deadlock when one pipe
    // fills its OS buffer while the other is still being drained.
    let stdout_handle = child.take_stdout();
    let stderr_handle = child.take_stderr();
    let stdout_progress = progress.cloned();
    let stderr_progress = progress.cloned();

    let run = async {
        let (stdout, stderr) = tokio::try_join!(
            read_and_forward(
                stdout_handle,
                ToolUpdateKind::Stdout,
                stdout_progress,
                output_sink,
            ),
            read_and_forward(
                stderr_handle,
                ToolUpdateKind::Stderr,
                stderr_progress,
                output_sink,
            ),
        )?;
        let exit_code = child.wait().await?;
        Ok::<_, anyhow::Error>((exit_code, stdout, stderr))
    };

    // Race the command (bounded by `timeout`) against cancellation. The
    // losing branch's future is dropped, releasing its borrow of `child`, so
    // the child can be killed afterwards.
    let outcome = match cancel {
        Some(cancel) => tokio::select! {
            _ = cancel.cancelled() => CommandOutcome::Cancelled,
            outcome = with_timeout(run, timeout) => outcome,
        },
        None => with_timeout(run, timeout).await,
    };

    match outcome {
        CommandOutcome::Finished(Ok((exit_code, stdout, stderr))) => {
            Ok((exit_code, stdout, stderr, ExternalEndState::Streamed))
        }
        CommandOutcome::Finished(Err(error)) => Err(error),
        CommandOutcome::TimedOut { timeout_secs } => {
            // `run` was dropped, releasing its borrow of `child`, so the
            // process can be killed now (SIGTERM, then SIGKILL after 5s on
            // Unix, via `ChildProcess::kill`).
            child.kill().await?;
            Ok((
                -1,
                String::new(),
                format!("command timed out after {timeout_secs}s"),
                ExternalEndState::TimedOut,
            ))
        }
        CommandOutcome::Cancelled => {
            child.kill().await?;
            Ok((
                -1,
                String::new(),
                "command cancelled".to_string(),
                ExternalEndState::Cancelled,
            ))
        }
    }
}

/// Run `run`, applying `timeout` when given. No timeout when `None`.
async fn with_timeout(
    run: impl Future<Output = anyhow::Result<(i32, String, String)>>,
    timeout: Option<Duration>,
) -> CommandOutcome {
    match timeout {
        Some(timeout) => match tokio::time::timeout(timeout, run).await {
            Ok(result) => CommandOutcome::Finished(result),
            Err(_elapsed) => CommandOutcome::TimedOut {
                timeout_secs: timeout.as_secs(),
            },
        },
        None => CommandOutcome::Finished(run.await),
    }
}

/// Cap on the foreground output retained in memory (1 MiB). Same value as
/// [`crate::task::MAX_TASK_OUTPUT_BYTES`], the cap of the task row the output
/// is mirrored into; keep the two in step.
const MAX_FOREGROUND_OUTPUT_BYTES: usize = 1024 * 1024;

/// The foreground output as one stream in chunk-arrival order (stdout and
/// stderr interleaved, no separator markers), capped at
/// [`MAX_FOREGROUND_OUTPUT_BYTES`]: once exceeded the head is dropped and the
/// dropped byte count accumulated so the loss can be disclosed.
#[derive(Default)]
struct MergedOutput {
    text: String,
    dropped_bytes: usize,
}

impl MergedOutput {
    fn push(&mut self, chunk: &str) {
        // A single oversized chunk is first reduced to its own tail.
        let kept = crate::task::tail_bytes(chunk, MAX_FOREGROUND_OUTPUT_BYTES);
        self.dropped_bytes += chunk.len() - kept.len();
        self.text.push_str(kept);
        if self.text.len() > MAX_FOREGROUND_OUTPUT_BYTES {
            let mut cut = self.text.len() - MAX_FOREGROUND_OUTPUT_BYTES;
            // Round up to a char boundary so the retained text stays valid.
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.dropped_bytes += cut;
        }
    }

    /// The model-visible text: the retained output, led by a disclosure line
    /// when bytes were dropped. Unchanged output is returned byte-for-byte.
    fn into_disclosed_text(self) -> String {
        if self.dropped_bytes == 0 {
            return self.text;
        }
        format!(
            "[Output truncated: kept the last {} bytes, dropped {} bytes from the start]\n{}",
            self.text.len(),
            self.dropped_bytes,
            self.text
        )
    }
}

/// The model-visible output budget (US-OC2): one command's result may occupy
/// at most this many bytes of model context before the view layer elides its
/// middle. Half goes to the head window and half to the tail, because command
/// output distributes its value at both ends — headline statistics up front,
/// the summary at the end — and a failure detail sitting in the middle is
/// exactly the case a tail-only cut loses.
///
/// The view cluster below is consumed by the settled-result pipeline
/// ([`bounded_disclosed_text`] → [`format_external_result`]): a natural
/// completion and a detach/timeout conversion both bound what they disclose.
pub(crate) const FOREGROUND_VIEW_BUDGET: usize = 16 * 1024;

/// A bounded model-visible view of a command's captured output (US-OC2): the
/// first and last halves of the budget with an elision notice naming the
/// total, plus the structured pieces so the caller composes the retrieval
/// handle into the notice — omission and the way back to the full output are
/// disclosed on the same line. Output within the budget passes through
/// byte-identical (the view layer is zero-touch there).
pub(crate) struct BoundedView {
    /// The composed model-visible text, carrying the notice **without** the
    /// retrieval handle; [`BoundedView::with_handle`] folds the handle in.
    pub text: String,
    /// The head window — empty when the output fits the budget.
    pub head: String,
    /// The tail window — empty when the output fits the budget.
    pub tail: String,
    /// Bytes between the two windows; 0 when the output fits the budget.
    pub elided_bytes: usize,
    /// The view's input length — the total the notice reports.
    pub total_bytes: usize,
}

impl BoundedView {
    /// Compose the final text with the retrieval handle folded into the
    /// elision notice (`...; saved output: {handle}]`). A `None` handle means
    /// nothing was retained to point at (no persistence layer, a failed
    /// append): the notice then states the omission alone and closes on `]` —
    /// never a dangling `saved output: ` clause promising a read-back that
    /// does not exist.
    ///
    /// Within the budget the text comes back unchanged: the view elided
    /// nothing, so it has no omission to pair and the handle line stays the
    /// caller's business.
    pub(crate) fn with_handle(self, handle: Option<&str>) -> String {
        if self.elided_bytes == 0 {
            return self.text;
        }
        let notice = elision_notice(self.total_bytes, handle);
        compose_view(&self.head, &notice, &self.tail)
    }
}

/// The elision notice line. It always names the total and the kept halves; a
/// caller holding a retrieval handle gets it appended inside the same
/// brackets, so the model never reads an omission without the way back.
fn elision_notice(total_bytes: usize, handle: Option<&str>) -> String {
    match handle {
        Some(handle) => format!(
            "[Output elided: kept first 8 KiB + last 8 KiB of {total_bytes} bytes; \
             saved output: {handle}]"
        ),
        None => format!("[Output elided: kept first 8 KiB + last 8 KiB of {total_bytes} bytes]"),
    }
}

/// Join the head window, the notice line, and the tail window. A head that
/// already ends on a line boundary is not padded with a second newline, so
/// line-oriented output reads as whole lines around the notice.
fn compose_view(head: &str, notice: &str, tail: &str) -> String {
    let mut text = String::with_capacity(head.len() + notice.len() + tail.len() + 2);
    text.push_str(head);
    if !head.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(notice);
    text.push('\n');
    text.push_str(tail);
    text
}

/// Where the head window ends: the first `half` bytes floored to a UTF-8
/// character boundary, then advanced past the next newline so the elided
/// region begins at a line start rather than mid-line.
///
/// Line alignment is best-effort, in two senses: a stream with no newline in
/// reach keeps the byte-aligned cut (compiler output commonly has none), and
/// the search never grows the head past the whole budget — otherwise one
/// pathological long line would swallow the view it is supposed to bound.
fn head_window_end(total: &str, half: usize) -> usize {
    let mut end = half.min(total.len());
    while end > 0 && !total.is_char_boundary(end) {
        end -= 1;
    }
    let search_end = total.len().min(FOREGROUND_VIEW_BUDGET).max(end);
    match total.as_bytes()[end..search_end]
        .iter()
        .position(|&b| b == b'\n')
    {
        Some(offset) => end + offset + 1,
        None => end,
    }
}

/// The tail window: the last `half` bytes of `remaining`, floored to a
/// character boundary by [`crate::task::tail_bytes`], then advanced past its
/// first newline so the window starts at a line start. Best-effort in the same
/// sense as [`head_window_end`] — no newline in reach keeps the byte-aligned
/// cut, and a newline that closes the cut range keeps it too (advancing past
/// it would empty the window, and an empty tail would silently drop the very
/// end-of-output detail a tail window exists to keep).
fn tail_window(remaining: &str, half: usize) -> &str {
    let tail = crate::task::tail_bytes(remaining, half);
    match tail.as_bytes().iter().position(|&b| b == b'\n') {
        Some(offset) if offset + 1 < tail.len() => &tail[offset + 1..],
        _ => tail,
    }
}

/// US-OC2: the disclosed text with the view applied. Output within the
/// budget passes through untouched; an over-budget capture is replaced by its
/// head and tail windows plus the elision notice, which names the total and
/// (when `handle` is present) the way back — see [`BoundedView::with_handle`].
fn bounded_disclosed_text(text: String, handle: Option<&str>) -> String {
    bounded_view(&text).with_handle(handle)
}

/// US-OC1: the handle of a settled natural completion — `Some` only when the
/// append really landed bytes on disk. A zero-byte persistence result means
/// the size probe failed (the same outcome as a failed append), and such a
/// handle would point at nothing.
pub(crate) fn settled_handle(task_id: &str, outcome: Option<&AppendOutcome>) -> Option<String> {
    outcome
        .filter(|outcome| outcome.persisted_bytes > 0)
        .map(|outcome| output_handle_line(task_id, outcome))
}

/// US-OC2: build the model-visible view of a command's captured output — head
/// and tail windows of half the budget each, with an elision notice between
/// them. A single command therefore cannot flood the context, and whatever it
/// elides is disclosed with its total size. Output within the budget passes
/// through byte-identical; the function is pure and idempotent.
pub(crate) fn bounded_view(total: &str) -> BoundedView {
    let total_bytes = total.len();
    let pass_through = |text: &str| BoundedView {
        text: text.to_string(),
        head: String::new(),
        tail: String::new(),
        elided_bytes: 0,
        total_bytes,
    };
    if total_bytes <= FOREGROUND_VIEW_BUDGET {
        return pass_through(total);
    }

    let half = FOREGROUND_VIEW_BUDGET / 2;
    let head_end = head_window_end(total, half);
    let remaining = &total[head_end..];
    // The windows must stay disjoint and the elision must be real: when the
    // head reaches into what the tail window would take, the two halves
    // already cover the whole input — there is nothing to elide, and adding a
    // notice would only make the text longer than its input.
    if remaining.len() <= half {
        return pass_through(total);
    }

    let tail = tail_window(remaining, half);
    let head = &total[..head_end];
    let notice = elision_notice(total_bytes, None);
    BoundedView {
        text: compose_view(head, &notice, tail),
        head: head.to_string(),
        tail: tail.to_string(),
        elided_bytes: total_bytes - head.len() - tail.len(),
        total_bytes,
    }
}

/// Append a status line to the captured output the way the TS
/// `ToolResultBuilder` does (result-builder.ts:100-152): an empty body
/// yields the message alone; a body ending in a newline gets the message
/// directly; otherwise a newline separates them.
fn append_status_line(body: &str, message: &str) -> String {
    if body.is_empty() {
        message.to_string()
    } else if body.ends_with('\n') {
        format!("{body}{message}")
    } else {
        format!("{body}\n{message}")
    }
}

/// Format a settled foreground result for the model as plain text — the TS
/// `foregroundCompletionResult` semantics (bash.ts:454-484 +
/// `ToolResultBuilder`, result-builder.ts:100-152): the captured stdout/stderr
/// text plus a status line, never a JSON envelope (audit P2-2 —
/// the record shape of `tool.result` is unchanged, only how its text part is
/// produced).
///
/// - exit 0 → the captured text; `"Command executed successfully."` when
///   nothing was captured.
/// - any other exit → the captured text (or the `"Process exited with
///   code N"` placeholder when empty) plus `"Command failed with exit
///   code: N."`.
///
/// A foreground timeout never reaches this formatter — the run converts to a
/// background task instead (ADR-4); the re-armed deadline settles through the
/// task lifecycle, not the tool result.
fn format_bash_result(exit_code: i32, merged: String, handle: Option<&str>) -> ToolResult {
    format_external_result(exit_code, merged, handle)
}

/// US-OC1: the retrieval handle that closes a settled foreground result —
/// `Output saved: {n} bytes. Retrieve with TaskOutput id: {task_id} (log:
/// {path}).`. It names the persisted byte count, the row TaskOutput reads, and
/// where the full log lives, so a result that had to elide output (US-OC2) or
/// whose reader needs the whole capture always discloses the way back.
pub(crate) fn output_handle_line(task_id: &str, outcome: &AppendOutcome) -> String {
    let path = outcome
        .log_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unavailable>".to_string());
    format!(
        "Output saved: {} bytes. Retrieve with TaskOutput id: {task_id} (log: {path}).",
        outcome.persisted_bytes
    )
}

/// Format a settled foreground run of an external shell command (shared by
/// the Bash and PowerShell tools) as plain text — the TS
/// `foregroundCompletionResult` semantics (bash.ts:454-484 +
/// `ToolResultBuilder`, result-builder.ts:100-152): the captured stdout/stderr
/// text plus a status line, never a JSON envelope (audit P2-2 —
/// the record shape of `tool.result` is unchanged, only how its text part is
/// produced).
///
/// - exit 0 → the captured text; `"Command executed successfully."` when
///   nothing was captured.
/// - any other exit → the captured text (or the `"Process exited with
///   code N"` placeholder when empty) plus `"Command failed with exit
///   code: N."`.
///
/// The line order is fixed — body → status line → retrieval handle. `handle`
/// (`Some` only when the output really landed on disk, see
/// [`output_handle_line`]) closes a **non-empty** result; an empty capture
/// discloses nothing to retrieve, so its placeholder stands alone.
///
/// A foreground timeout never reaches this formatter — the run converts to a
/// background task instead (ADR-4); the re-armed deadline settles through the
/// task lifecycle, not the tool result.
pub(crate) fn format_external_result(
    exit_code: i32,
    captured: String,
    handle: Option<&str>,
) -> ToolResult {
    // An empty capture leaves the placeholder alone: there is nothing to
    // retrieve, so no handle may promise a read-back.
    let handle = if captured.is_empty() { None } else { handle };
    let (body, is_error) = if exit_code == 0 {
        if captured.is_empty() {
            ("Command executed successfully.".to_string(), false)
        } else {
            (captured, false)
        }
    } else {
        // TS bash.ts:478: the placeholder is written only when the builder
        // is still empty.
        let body = if captured.is_empty() {
            format!("Process exited with code {exit_code}")
        } else {
            captured
        };
        (
            append_status_line(
                &body,
                &format!("Command failed with exit code: {exit_code}."),
            ),
            true,
        )
    };
    let output = match handle {
        Some(handle) => append_status_line(&body, handle),
        None => body,
    };
    ToolResult {
        output: ToolOutput::text(output),
        is_error,
        note: None,
        stop_turn: false,
        truncated: false,
        injection: None,
    }
}

/// The deadline pinned when no timeout applies (`disable_timeout`): a
/// practically-unreachable instant, so the select arm simply never fires.
const NO_DEADLINE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 100);

/// Parameter object for `run_foreground_tracked` — one argument instead of 13.
struct RunForegroundTrackedInputs {
    pub process: Arc<dyn DynOsProcess>,
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub foreground_timeout_secs: Option<u64>,
    pub background_rearm_secs: Option<u64>,
    pub lifetime_exempt: bool,
    pub cancel: CancelToken,
    pub progress: ToolProgressHandle,
    pub tasks: Arc<TaskManager>,
    pub session_id: String,
    pub agent_id: String,
    pub tool_call_id: String,
    pub env_allowlist: Vec<String>,
    /// The command fence for this run (`None` when the policy is dark or
    /// the mode does not fence) — see [`BashTool::command_fence`].
    pub fence: Option<mirri_os::fence::CommandFence>,
}

/// Run a foreground command as a registered, detachable foreground task
/// (B7 D-3; `shell_command::run_tracked` is the loop template).
///
/// `foreground_timeout_secs` is `None` when `disable_timeout` was set,
/// otherwise the resolved foreground timeout (> 0 by construction). The turn's
/// `cancel` token kills the command when the turn is cancelled.
/// `background_rearm_secs` is the timeout re-armed after a timed-out foreground
/// run converts to background (`None` = `disable_timeout`, no second deadline).
///
/// - **Natural exit** → the task row settles `Completed{exit_code}` with the
///   accumulated output appended, and the ToolResult text is byte-identical
///   to the pre-B7 untracked payload (the settled-path tests pin it).
/// - **`task.detach`** (the release resolves `Detached`) → the run returns
///   the moved-to-background result immediately, and the STILL-RUNNING child
///   hands over to a spawned continuation that drains the remaining output
///   into the task row and settles it via
///   [`TaskManager::settle_background_run`].
/// - **Turn cancel** → the child is killed and the task settles `Stopped`.
/// - **Foreground timeout** → the child is NOT killed; the run is handed over
///   to the same background continuation as a `task.detach` (ADR-4), and the
///   task row converts to a background task re-armed with
///   `background_rearm_secs` (the continuation enforces that second deadline —
///   kill + settle `Failed` with the timeout reason when it elapses).
/// - **Spawn failure** → the task settles `Failed` and the result is the
///   execution-error spelling.
///
/// The foreground-timeout handover and a concurrent `task.detach` race on the
/// same child; an [`AtomicBool`] first-wins guard lets exactly one path hand
/// the child over (the loser falls through to its non-conversion handling).
///
/// Every path settles the registered row — a foreground run never leaves a
/// dangling `Running` task behind.
// The ten parameters are the plan's B7 R2 interface sketch (the tool's
// execution context plus the tracking faces) — same allowance the tool
// batch executor carries for its context fan-in.
async fn run_foreground_tracked(inputs: RunForegroundTrackedInputs) -> ToolResult {
    let RunForegroundTrackedInputs {
        process,
        command,
        cwd,
        foreground_timeout_secs,
        background_rearm_secs,
        lifetime_exempt,
        cancel,
        progress,
        tasks,
        session_id,
        agent_id,
        tool_call_id,
        env_allowlist,
        fence,
    } = inputs;
    let description = default_task_description(&command);
    let reg = tasks.register_foreground(
        TaskKind::Process {
            command: Some(command.clone()),
            dispatcher: Some(agent_id),
        },
        description.clone(),
        session_id,
        Some(tool_call_id),
    );
    let task_id = reg.task_id.clone();
    // US14.4: the exemption is stamped right at registration, so the very
    // first archive write (and any detach/timeout conversion thereafter)
    // already carries it — a sweeper tick between the registration and a
    // later mutation must never see a non-exempt row.
    if lifetime_exempt {
        tasks.set_lifetime_exempt(&task_id);
    }

    let (env, env_remove) = noninteractive_env_with(&env_allowlist);
    let opts = ExecOptions {
        cwd,
        env,
        env_remove,
        timeout_ms: foreground_timeout_secs.map(|secs| secs * 1000),
        // The fence resolved for this run (P-006 M0). A foreground→
        // background conversion (ADR-4) keeps draining THIS child rather
        // than re-spawning, so the confinement outlives the conversion.
        fence,
    };
    #[cfg(unix)]
    let (shell, shell_flag) = ("sh", "-c");
    #[cfg(windows)]
    // Hold the resolved path for the spawn below; `shell` borrows it.
    let bash = match mirri_os::shell::git_bash_for_bash_tool() {
        Ok(bash) => bash,
        Err(error) => {
            // The foreground path's error channel is ToolResult (not anyhow):
            // a resolution failure returns an actionable error result without
            // spawning, and settles the registered task row first.
            tasks.fail(&task_id, format!("Bash tool: {error}"));
            return ToolResult::error(format!("Bash tool: {error}"));
        }
    };
    #[cfg(windows)]
    let (shell, shell_flag) = (bash.as_str(), "-c");
    let mut child = match process.exec(shell, &[shell_flag, &command], &opts).await {
        Ok(child) => child,
        Err(error) => {
            tasks.fail(&task_id, format!("Bash failed to execute: {error}"));
            return ToolResult::error(format!("Bash failed to execute: {error}"));
        }
    };
    child.take_stdin();

    // The identity fingerprint lands on the row while the child is fresh —
    // a later foreground→background conversion (user detach or the timeout,
    // US14.1) then carries it into the archive untouched.
    capture_fingerprint(child.as_ref(), &tasks, &task_id);

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<ShellChunk>(64);
    let stdout_pump = tokio::spawn(pump_stream(
        child.take_stdout(),
        ToolUpdateKind::Stdout,
        chunk_tx.clone(),
    ));
    let stderr_pump = tokio::spawn(pump_stream(
        child.take_stderr(),
        ToolUpdateKind::Stderr,
        chunk_tx,
    ));

    let mut merged = MergedOutput::default();
    // First-wins guard (ADR-4 约束②): the foreground-timeout arm and the
    // `task.detach` release arm race on the same still-running child — exactly
    // one may hand it over. The compare_exchange must succeed BEFORE
    // `detach_foreground` fires the release that wakes the other arm.
    let backgrounded = std::sync::atomic::AtomicBool::new(false);
    let deadline = tokio::time::Instant::now()
        + foreground_timeout_secs.map_or(NO_DEADLINE, Duration::from_secs);
    let timeout_sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(timeout_sleep);

    loop {
        tokio::select! {
                // The foreground timeout elapsed: NOT killed — the run converts to
                // a background task (ADR-4), handed over like a `task.detach` and
                // re-armed with the background timeout. The first-wins guard is set
                // BEFORE `detach_foreground` fires the release, so a concurrent
                // user detach can't double-hand the child over.
                _ = &mut timeout_sleep => {
                    if backgrounded
                        .compare_exchange(
                            false,
                            true,
                            std::sync::atomic::Ordering::SeqCst,
                            std::sync::atomic::Ordering::SeqCst,
                        )
                        .is_err()
                    {
                        // The `task.detach` release arm already handed the child to
                        // the background continuation — answer without touching the
                        // (now continuation-owned) child.
                        return format_bash_result(-1, "command cancelled".to_string(), None);
                    }
                    tasks.detach_foreground(&task_id);
                    return hand_over_to_background(HandOverToBackgroundInputs {
            child,
            chunk_rx,
            tasks,
            task_id,
            description,
            foreground: merged,
            rearm: rearmed_deadline(background_rearm_secs),
            reason: Some("exceeded the foreground limit — automatically moved to background"),
        })
                    .await;
                }
                // The turn was cancelled: kill and settle as Stopped.
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    stdout_pump.abort();
                    stderr_pump.abort();
                    // The accumulated output rides the task row before the
                    // settle (BH9) — the post-cancel TaskOutput snapshot must
                    // read what the command printed before the cut, the same
                    // append→settle order as the natural-completion arm.
                    tasks.append_output(&task_id, &merged.text);
                    tasks.stop(&task_id);
                    return format_bash_result(-1, "command cancelled".to_string(), None);
                }
                // The foreground release fired — `task.detach` (Detached) or an
                // external terminal settle of the row (Terminal).
                reason = reg.released() => {
                    if reason == ForegroundReleaseReason::Detached
                        && tasks.get(&task_id).is_some_and(|task| task.detached)
                    {
                        // First-wins guard (ADR-4 约束②): the user's `task.detach`
                        // release races the foreground-timeout conversion — exactly
                        // one may hand the child over. Guard failure means the
                        // timeout arm already converted; the child belongs to the
                        // continuation, so just answer (never kill it here).
                        if backgrounded
                            .compare_exchange(
                                false,
                                true,
                                std::sync::atomic::Ordering::SeqCst,
                                std::sync::atomic::Ordering::SeqCst,
                            )
                            .is_err()
                        {
                            return format_bash_result(-1, "command cancelled".to_string(), None);
                        }
                        return hand_over_to_background(HandOverToBackgroundInputs {
            child,
            chunk_rx,
            tasks,
            task_id,
            description,
            foreground: merged,
            rearm: rearmed_deadline(background_rearm_secs),
            reason: None,
        })
                        .await;
                    }
                    // A Terminal release while the run is still looping: an
                    // external stop (task.cancel, session close, the timeout
                    // sweeper) already settled the row — kill the child and
                    // answer with the cancelled spelling. The row keeps its
                    // first-terminal status (our stop below is a no-op, kept
                    // as a belt-and-braces settle).
                    let _ = child.kill().await;
                    stdout_pump.abort();
                    stderr_pump.abort();
                    // The accumulated output rides the task row before the
                    // belt-and-braces settle (BH9) — the external stop must not
                    // discard what the command printed before it landed, the
                    // same append→settle order as the natural-completion arm.
                    tasks.append_output(&task_id, &merged.text);
                    tasks.stop(&task_id);
                    return format_bash_result(-1, "command cancelled".to_string(), None);
                }
                chunk = chunk_rx.recv() => {
                    let Some(ShellChunk { kind, text }) = chunk else {
                        // Both pumps hit EOF: the command finished — wait for
                        // the exit code, append the accumulated output to the
                        // row, and settle Completed. (Select coin-flip note:
                        // when EOF and a fired detach release are both ready,
                        // either arm may win; both converge on a correct
                        // terminal state — the detach arm hands the
                        // already-exited child to the continuation, which
                        // settles with the same exit code.)
                        let exit_code = child.wait().await.unwrap_or(-1);
                        // US-OC1: the append must land BEFORE the view is built —
                        // the handle reports the bytes on disk only when the
                        // append really retained them.
                        let outcome = tasks.append_output(&task_id, &merged.text);
                        tasks.complete(&task_id, exit_code);
                        let handle = settled_handle(&task_id, outcome.as_ref());
                        return format_bash_result(
                            exit_code,
                            bounded_view(&merged.into_disclosed_text())
                                .with_handle(handle.as_deref()),
                            handle.as_deref(),
                        );
                    };
                    // `kind` only routes the live progress update; the retained
                    // text is one arrival-ordered stream.
                    if matches!(kind, ToolUpdateKind::Stdout | ToolUpdateKind::Stderr) {
                        merged.push(&text);
                    }
                    progress.send(ToolUpdate {
                        kind,
                        text: Some(text),
                        percent: None,
                        custom_kind: None,
                        custom_data: None,
                    });
                }
            }
    }
}

/// Parameter object for `hand_over_to_background` — one argument instead of 8.
struct HandOverToBackgroundInputs<'a> {
    pub child: Box<dyn DynChildProcess>,
    pub chunk_rx: mpsc::Receiver<ShellChunk>,
    pub tasks: Arc<TaskManager>,
    pub task_id: String,
    pub description: String,
    pub foreground: MergedOutput,
    pub rearm: Option<Duration>,
    pub reason: Option<&'a str>,
}

/// Hand the still-running child to a background continuation: fold the
/// foreground window's output into the task row, attach the D-63 kill signal,
/// spawn the draining loop (settled by [`TaskManager::settle_background_run`]),
/// and return the moved-to-background result the caller answers the model with.
///
/// The continuation also enforces the re-armed deadline (ADR-4 约束①): when
/// `rearm` is `Some`, an extra select arm kills the child and settles the task
/// `Failed` with the timeout reason once the second deadline elapses. A `None`
/// rearm (`disable_timeout`) armes the [`NO_DEADLINE`] sleep instead, so the
/// run is never killed by timeout.
///
/// `reason` augments the returned message with an explanatory line — `None`
/// for a user-initiated `task.detach`, `Some(..)` for the foreground-timeout
/// conversion. The caller owns the first-wins guard; exactly one handover.
async fn hand_over_to_background(inputs: HandOverToBackgroundInputs<'_>) -> ToolResult {
    let HandOverToBackgroundInputs {
        mut child,
        mut chunk_rx,
        tasks,
        task_id,
        description,
        foreground,
        rearm,
        reason,
    } = inputs;
    // The foreground window's output rides the task row (the panel and
    // TaskOutput read it there), then the still-running child hands over to
    // the background continuation (the `!` runner's finish_detached shape,
    // plus the kill signal the detached run needs so a TaskStop really kills
    // the OS process — D-63).
    let outcome = tasks.append_output(&task_id, &foreground.text);
    let signal = CancelToken::new();
    tasks.attach_signal(&task_id, signal.clone());
    let tasks_for_run = Arc::clone(&tasks);
    let continuation_task_id = task_id.clone();
    // Re-armed deadline: `None` (= disable_timeout) arms the unreachable
    // NO_DEADLINE sleep so the arm simply never fires — never a real second
    // deadline when `disable_timeout` exempts the run.
    let rearm = rearm.unwrap_or(NO_DEADLINE);
    // Process-liveness heartbeat (ADR-004 batch a gap, the session-f1e24e04
    // incident): a backgrounded command IS alive — a long silent command (a
    // full cargo test emitting no output for minutes) must keep its
    // heartbeat advancing, so neither `is_stale` nor a waiting turn's
    // watchdog feed sees a dead task. Same rule `drive_with_process_heartbeat`
    // (task.rs) applies to the `spawn_with_signal` path; the foreground-timeout
    // hand-over path forgot it. The ticker beats at a quarter of the
    // heartbeat window (four beats per window — a single dropped beat cannot
    // read as stale), with `MissedTickBehavior::Delay` so a busy runtime
    // coalesces missed beats instead of firing a burst. The first tick fires
    // immediately (tokio's `interval` semantics) — harmless: registration
    // already seeded the heartbeat, and a beat on a live process is always
    // truthful. No configured heartbeat window → liveness detection is
    // disabled → no ticker.
    let mut heartbeat_ticker = tasks.heartbeat_interval().map(|interval| {
        let mut ticker = tokio::time::interval(interval / 4);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker
    });
    tokio::spawn(async move {
        let rearm_deadline = tokio::time::Instant::now() + rearm;
        let rearm_sleep = tokio::time::sleep_until(rearm_deadline);
        tokio::pin!(rearm_sleep);
        // Belt-and-braces for the fire->attach window: a stop that landed
        // between the release fire and the signal attach flips the row
        // terminal without firing the (not-yet-attached) signal — kill the
        // child now instead of letting it run under an already-terminal row
        // (the row keeps its first-terminal status; no settle needed).
        if tasks_for_run
            .get(&continuation_task_id)
            .is_some_and(|task| task.status.is_terminal())
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return;
        }
        loop {
            tokio::select! {
                // The process-liveness heartbeat: a pending, silent
                // process is still alive — keep the heartbeat advancing so
                // `is_stale` and the waiting turns' liveness feed stay fed.
                _ = async { match heartbeat_ticker.as_mut() {
                    Some(ticker) => ticker.tick().await,
                    // Liveness detection disabled: this arm never fires.
                    None => std::future::pending().await,
                }} => {
                    tasks_for_run.heartbeat(&continuation_task_id);
                }
                _ = &mut rearm_sleep => {
                    // The re-armed deadline elapsed: kill the child and settle
                    // the task Failed with the timeout reason (the same wording
                    // the foreground-timeout settle used).
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    tasks_for_run.fail(
                        &continuation_task_id,
                        format!("command timed out after {}s", rearm.as_secs()),
                    );
                    return;
                }
                _ = signal.cancelled() => {
                    // The stop's signal fired first — kill the child and
                    // settle the honest Stopped (the cancelled-arm rule of
                    // settle_background_run).
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    tasks_for_run
                        .settle_background_run(
                            &continuation_task_id,
                            Some(signal),
                            Ok((0, String::new(), String::new())),
                        )
                        .await;
                    return;
                }
                chunk = chunk_rx.recv() => {
                    let Some(ShellChunk { text, .. }) = chunk else {
                        // Both pumps hit EOF: the command finished — settle
                        // with its exit code.
                        let exit_code = child.wait().await.unwrap_or(-1);
                        tasks_for_run
                            .settle_background_run(
                                &continuation_task_id,
                                Some(signal),
                                Ok((exit_code, String::new(), String::new())),
                            )
                            .await;
                        return;
                    };
                    tasks_for_run.append_output(&continuation_task_id, &text);
                }
            }
        }
    });
    // US-OC1/OC2: the `foreground_output` section is a view, not the whole
    // window — it is bounded to the model-visible budget. The handle here
    // matters only to the elision notice, which must point at the retrieval
    // face that actually exists *now*: for a run converted to background that
    // is the still-running row (TaskOutput id), not a settled log — so the
    // notice names the task id alone and the metadata block above (task_id,
    // next_step) carries the full way back.
    let handle = settled_handle(&task_id, outcome.as_ref()).map(|_| format!("task {task_id}"));
    ToolResult {
        output: ToolOutput::text(moved_to_background_output(
            &task_id,
            &description,
            reason,
            &bounded_disclosed_text(foreground.into_disclosed_text(), handle.as_deref()),
        )),
        is_error: false,
        note: None,
        stop_turn: false,
        truncated: false,
        injection: None,
    }
}

/// Capture the spawned child's process identity fingerprint (ADR-012 a)
/// onto a registered task row.
///
/// Called on BOTH spawn paths — the direct background start
/// ([`start_background_command`]) and the foreground runner
/// ([`run_foreground_tracked`]) — so a foreground→background conversion
/// (user `task.detach` or the foreground timeout, US14.1) carries the
/// identity into the archive without the conversion paths needing to know
/// about it.
///
/// Recording semantics (ADR-012 a/b):
/// - no `pgid` (non-Unix or a process double without a group) → record
///   nothing;
/// - probe alive → record `start_ticks` (0 when the platform cannot read
///   it — the judgment side degrades to "cannot determine");
/// - probe not alive (the child died between spawn and probe) or probe
///   error → record nothing — no archive may point at a fingerprint no
///   live process backs. The load-time reconcile / startup sweep own a
///   fingerprint-less row's verdict.
///
/// This is a best-effort bookkeeping write: a failed capture is logged and
/// otherwise ignored — the command run itself must never fail because
/// identity capture did.
fn capture_fingerprint(child: &dyn DynChildProcess, tasks: &TaskManager, task_id: &str) {
    let pid = child.pid() as i32;
    let Some(pgid) = child.pgid() else {
        tracing::debug!(task_id, pid, "no process group on child — no fingerprint");
        return;
    };
    // Probe semantics (ADR-012 b): a probe that CAN determine aliveness and
    // says not-alive means the child died between spawn and probe (or the
    // caller raced a reaped pid) — record nothing, so no archive ever points
    // at a fingerprint no live process backs. A probe that cannot read start
    // ticks on a LIVE process degrades to `start_ticks: 0` — the judgment
    // side reads 0 as "cannot determine". (Process doubles without a real OS
    // process never get this far — their trait-default `pgid()` gates them
    // out above.)
    let start_ticks = match probe_process(pid) {
        Ok(probe) if probe.alive => probe.start_ticks.unwrap_or(0),
        Ok(_) => {
            tracing::debug!(
                task_id,
                pid,
                "process not alive at capture — no fingerprint"
            );
            return;
        }
        Err(error) => {
            tracing::debug!(task_id, pid, %error, "process probe failed — no fingerprint");
            return;
        }
    };
    tasks.set_fingerprint(
        task_id,
        ProcessFingerprint {
            pid,
            pgid,
            start_ticks,
        },
    );
}

/// Parameter object for `start_background_command` — one argument instead of 10.
pub struct StartBackgroundCommandInputs {
    pub process: Arc<dyn DynOsProcess>,
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub timeout_secs: Option<u64>,
    pub lifetime_exempt: bool,
    pub description: String,
    pub tasks: Arc<TaskManager>,
    pub session_id: String,
    pub dispatcher: String,
    pub env_allowlist: Vec<String>,
    /// The fence resolved at dispatch (`None` when the policy is dark or the
    /// mode does not fence) — the background run confines exactly like the
    /// foreground one.
    pub fence: Option<mirri_os::fence::CommandFence>,
}

/// Start a background command through
/// [`TaskManager::spawn_background_with_signal`] and return the task id
/// immediately (no waiting for completion).
///
/// The detached run receives its own [`CancelToken`] (D-63): a
/// `TaskStop`/session-close stop now actually kills the OS process — the
/// pre-B1 wiring left stopped background commands running as orphans — and
/// the kill escalates inside `mirri-os` (SIGTERM → 5s → SIGKILL on the
/// process group). The registration consumes a `[task] maxRunningTasks`
/// slot (TS `assertCanRegister` counts every detached entry, bash
/// included): at capacity the command does not start and the producer
/// surfaces the capacity message to the model.
pub async fn start_background_command(inputs: StartBackgroundCommandInputs) -> ToolResult {
    let StartBackgroundCommandInputs {
        process,
        command,
        cwd,
        timeout_secs,
        lifetime_exempt,
        description,
        tasks,
        session_id,
        dispatcher,
        env_allowlist,
        fence,
    } = inputs;
    let command_for_info = command.clone();
    // The manager clone rides the runner closure (the spawn call itself
    // borrows the Arc receiver).
    let tasks_for_run = Arc::clone(&tasks);
    let task_id = match tasks.spawn_background_with_signal(
        TaskKind::Process {
            command: Some(command_for_info),
            dispatcher: Some(dispatcher),
        },
        description.clone(),
        session_id,
        // The factory receives the minted task id: the fingerprint capture
        // inside the runner addresses the row this spawn just registered.
        |cancel, task_id| {
            Box::pin(async move {
                run_bash_background(RunBashBackgroundInputs {
                    process,
                    command: &command,
                    cwd,
                    timeout_secs,
                    cancel,
                    tasks: &tasks_for_run,
                    task_id: &task_id,
                    env_allowlist: &env_allowlist,
                    fence,
                })
                .await
            })
        },
    ) {
        Ok(task_id) => task_id,
        Err(message) => {
            return ToolResult {
                output: ToolOutput::text(message),
                is_error: true,
                note: None,
                stop_turn: false,
                truncated: false,
                injection: None,
            };
        }
    };
    // US14.4: stamp the exemption on the just-registered row. The stamp
    // rides AFTER the spawn deliberately — the exempt registration must
    // keep the signal wiring, capacity accounting, and the running child
    // (a bare register would start nothing and stoppable-by-signal
    // nothing). The ordering leaves only a milliseconds-wide window
    // where the row exists but is not yet exempt — observable only
    // under an abnormally small ceiling configuration, and even then
    // only because a sweep pass's directory enumeration can observe the
    // fresh archive progressively.
    if lifetime_exempt {
        tasks.set_lifetime_exempt(&task_id);
    }
    ToolResult {
        output: ToolOutput::text(background_started_output(&task_id, &description)),
        is_error: false,
        note: None,
        stop_turn: false,
        truncated: false,
        injection: None,
    }
}

/// Parameter object for `run_bash_background` — one argument instead of 8.
struct RunBashBackgroundInputs<'a> {
    pub process: Arc<dyn DynOsProcess>,
    pub command: &'a str,
    pub cwd: Option<PathBuf>,
    pub timeout_secs: Option<u64>,
    pub cancel: CancelToken,
    pub tasks: &'a TaskManager,
    pub task_id: &'a str,
    pub env_allowlist: &'a [String],
    /// The fence the dispatch resolved for this run.
    pub fence: Option<mirri_os::fence::CommandFence>,
}

/// Run a command to completion for a background task.
///
/// Every merged output chunk lands on the task row as it arrives (BH4,
/// B-ADR-15: the per-chunk output-append sink), so a running task's row
/// shows the latest tail without waiting for the settlement. The returned
/// stdout/stderr are therefore always empty — the settlement's append
/// ([`TaskManager::settle_background_run`]) is a strict no-op on every
/// path, the same empty-triple shape the post-detach continuation settles
/// with (`hand_over_to_background`); the timeout/cancel arms' synthetic
/// reasons (never stream content) are landed on the row HERE, by the
/// runner, so a cut-short task row still carries why it ended.
///
/// Collects stdout/stderr for the task's accumulated output and applies the
/// same optional timeout (killing the process group on timeout). The turn's
/// cancel token deliberately does not propagate — a background task outlives
/// the turn that started it — but the task's OWN cancel token does (D-63):
/// a fired token kills the process (the `run_shell_command` cancel race),
/// so `TaskStop` / session close reach the OS process.
///
/// The spawned child's identity fingerprint is attached to the task row
/// (ADR-012 a, US14.1) right after the spawn — before the (potentially
/// long) command runs — so the archive points at the real process from the
/// start. `task_id` is the pre-registered row id
/// ([`TaskManager::spawn_background_with_signal`] registers before invoking
/// this runner).
async fn run_bash_background(
    inputs: RunBashBackgroundInputs<'_>,
) -> anyhow::Result<(i32, String, String)> {
    let RunBashBackgroundInputs {
        process,
        command,
        cwd,
        timeout_secs,
        cancel,
        tasks,
        task_id,
        env_allowlist,
        fence,
    } = inputs;
    let fenced = fence.is_some();
    let (env, env_remove) = noninteractive_env_with(env_allowlist);
    let opts = ExecOptions {
        cwd,
        env,
        env_remove,
        timeout_ms: timeout_secs.map(|secs| secs * 1000),
        fence,
    };
    let (exit_code, _stdout, stderr, end_state) = run_shell_command(RunShellCommandInputs {
        process: process.as_ref(),
        command,
        opts: &opts,
        timeout: timeout_secs.map(Duration::from_secs),
        cancel: Some(&cancel),
        progress: None,
        fingerprint_sink: Some((task_id, tasks)),
        output_sink: Some((task_id, tasks)),
    })
    .await?;
    // The chunks already landed per-append; the settlement's append must be
    // a strict no-op on every path. A timeout/cancel cut the streams short,
    // so their synthetic reason (never stream content) is landed HERE by the
    // runner instead; the skeleton owns the strings, the landing owns the
    // task row — the row never learns a message twice and never misses one.
    //
    // P-006 M1: a FENCED run that failed gets the conditional remedy line
    // landed the same way. The task row is what the model reads — the
    // `TaskOutput` snapshot now and the completion notification's preview
    // later — so the marker lives where the failure does.
    if fenced && exit_code != 0 {
        tasks.append_output(
            task_id,
            &format!("\n{}", crate::shell_command::FENCED_FAILURE_MARKER),
        );
    }
    match end_state {
        ExternalEndState::Streamed => Ok((exit_code, String::new(), String::new())),
        ExternalEndState::TimedOut | ExternalEndState::Cancelled => {
            tasks.append_output(task_id, &stderr);
            Ok((exit_code, String::new(), String::new()))
        }
    }
}

/// The model-visible message returned when a background task is started.
fn background_started_output(task_id: &str, description: &str) -> String {
    format!(
        "task_id: {task_id}\n\
         description: {description}\n\
         status: running\n\
         next_step: The task runs in the background — you will be automatically \
         notified when it completes — that notification is the only completion \
         signal. Continue with your current work. A single non-blocking \
         TaskOutput snapshot is allowed only with a reason (unusual silence, the \
         user asks, a suspected hang), at most once every few minutes; never wait \
         on it with block=true.\n\
         next_step: Use TaskStop only if the task must be cancelled."
    )
}

/// The model-visible message returned when a foreground run is moved to the
/// background mid-flight (the TS `foreground_detached` result of
/// `BashTool.backgroundStartedResult`, B7 D-3 / ADR-4): task id, description,
/// the next-step guidance, the human shell hint, and — when the foreground
/// window captured anything — a `foreground_output:` section carrying it.
///
/// `reason` optionally leads with an explanatory line: `None` for a
/// user-initiated `task.detach`; `Some(..)` for the foreground-timeout
/// conversion so the model sees WHY the run moved to the background.
fn moved_to_background_output(
    task_id: &str,
    description: &str,
    reason: Option<&str>,
    foreground_output: &str,
) -> String {
    let reason_head = reason
        .map(|reason| format!("reason: {reason}\n"))
        .unwrap_or_default();
    let metadata = format!(
        "{reason_head}\
         task_id: {task_id}\n\
         description: {description}\n\
         status: running\n\
         automatic_notification: true\n\
         next_step: The task now runs in the background. You will be automatically \
         notified when it completes — that notification is the only completion \
         signal. Continue with your current work. A single non-blocking \
         TaskOutput snapshot is allowed only with a reason (unusual silence, the \
         user asks, a suspected hang), at most once every few minutes; never wait \
         on it with block=true.\n\
         human_shell_hint: Tell the human to run /tasks to open the interactive \
         background-task panel."
    );
    if foreground_output.is_empty() {
        metadata
    } else {
        format!("{metadata}\n\nforeground_output:\n{foreground_output}")
    }
}

#[cfg(test)]
mod tests {
    /// Strings helper for the pure remove-set tests.
    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    async fn should_not_pass_a_token_variable_to_the_child_when_the_parent_exports_one() {
        // Given the parent exports a token variable (guard restores on drop)
        let mut guard = mirri_test_support::env::async_lock().await;
        guard.set("FOO_API_TOKEN", "s3cret");
        let process: Arc<dyn DynOsProcess> = Arc::new(mirri_os::LocalProcess::new());
        let (env, env_remove) = noninteractive_env_with(&[]);
        let opts = ExecOptions {
            env,
            env_remove,
            ..Default::default()
        };

        // When a child prints its environment
        let (_, stdout, _, _) = run_shell_command(RunShellCommandInputs {
            process: process.as_ref(),
            command: "env",
            opts: &opts,
            timeout: None,
            cancel: None,
            progress: None,
            fingerprint_sink: None,
            output_sink: None,
        })
        .await
        .unwrap();

        // Then the token is absent while managed variables are present
        assert!(!stdout.contains("FOO_API_TOKEN"), "leaked: {stdout}");
        assert!(stdout.contains("NO_COLOR=1"));
    }

    #[test]
    fn should_pass_an_allowlisted_variable_when_it_matches_the_sensitive_pattern() {
        // Given a sensitive-looking variable that is allowlisted
        let managed = HashMap::new();
        let vars = names(&["BH_ALLOWED_SECRET", "OTHER_SECRET"]);

        // When the remove set is built
        let remove = build_remove_set(&managed, &vars, &names(&["BH_ALLOWED_SECRET"]));

        // Then only the non-allowlisted one is removed
        assert_eq!(remove, names(&["OTHER_SECRET"]));
    }

    #[test]
    fn should_keep_engine_injected_variables_even_when_their_names_look_sensitive() {
        // Given a managed (engine-injected) name that matches the pattern
        let managed = HashMap::from([("MY_TOKEN_SHELL".to_string(), "x".to_string())]);
        let vars = names(&["MY_TOKEN_SHELL", "PLAIN_TOKEN", "HOME"]);

        // When the remove set is built
        let remove = build_remove_set(&managed, &vars, &[]);

        // Then the managed name is kept out of the remove set
        assert_eq!(remove, names(&["PLAIN_TOKEN"]));
    }

    #[test]
    fn should_match_sensitive_names_case_insensitively_when_building_the_remove_set() {
        // Given mixed-case sensitive names and a clean one
        let vars = names(&["my_api_key", "MY_api_KEY", "Db_PassWord", "PATH"]);

        // When the remove set is built
        let remove = build_remove_set(&HashMap::new(), &vars, &[]);

        // Then every sensitive spelling is caught, the clean one is not
        assert_eq!(remove, names(&["my_api_key", "MY_api_KEY", "Db_PassWord"]));
    }

    use super::*;

    use crate::task::{TaskStatus, WaitResult};
    use crate::tool::ExecutableToolContext;
    use std::sync::Mutex as StdMutex;

    /// The engine-default local process provider, as the registered tool
    /// receives it.
    fn local_process() -> Arc<dyn DynOsProcess> {
        Arc::new(mirri_os::LocalProcess::new())
    }

    /// A deterministic AsyncRead that yields the given byte chunks one read
    /// at a time — lets tests pin exact chunk boundaries (including a UTF-8
    /// sequence split across chunks).
    struct ScriptedRead {
        chunks: Vec<Vec<u8>>,
    }

    impl tokio::io::AsyncRead for ScriptedRead {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if self.chunks.is_empty() || self.chunks[0].is_empty() {
                return std::task::Poll::Ready(Ok(()));
            }
            // Wake immediately so a subsequent poll can consume the next
            // chunk without a real reactor.
            cx.waker().wake_by_ref();
            let chunk = self.chunks.remove(0);
            buf.put_slice(&chunk);
            std::task::Poll::Ready(Ok(()))
        }
    }

    fn record_progress() -> (
        crate::tool::ToolProgressHandle,
        Arc<StdMutex<Vec<crate::tool::ToolUpdate>>>,
    ) {
        let updates: Arc<StdMutex<Vec<crate::tool::ToolUpdate>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let recorder = Arc::clone(&updates);
        let handle = crate::tool::ToolProgressHandle::with_sink(Arc::new(move |update| {
            recorder.lock().unwrap().push(update);
        }));
        (handle, updates)
    }

    #[tokio::test]
    async fn should_stream_stdout_and_stderr_updates_when_progress_handle_is_wired() {
        // Given a wired progress handle and a command writing to both streams
        let (progress, updates) = record_progress();

        // When the command runs
        let (result, _tasks) = run_tracked(
            local_process(),
            "printf 'out'; printf 'err' >&2",
            Some(30),
            CancelToken::new(),
            progress,
        )
        .await;

        // Then the updates carry both kinds and the final result stays whole
        let updates = updates.lock().unwrap();
        let stdout_text: String = updates
            .iter()
            .filter(|u| u.kind == ToolUpdateKind::Stdout)
            .filter_map(|u| u.text.clone())
            .collect();
        let stderr_text: String = updates
            .iter()
            .filter(|u| u.kind == ToolUpdateKind::Stderr)
            .filter_map(|u| u.text.clone())
            .collect();
        assert_eq!(stdout_text, "out");
        assert_eq!(stderr_text, "err");
        assert!(updates.iter().all(|u| u.percent.is_none()));

        let text = output_text(&result);
        // One arrival-ordered stream: no synthetic separator between chunks.
        assert_eq!(text, "outerr");
    }

    #[tokio::test]
    async fn should_stream_every_chunk_when_output_exceeds_the_read_buffer() {
        // Given a wired progress handle and a command emitting 20000 bytes
        let (progress, updates) = record_progress();

        // When the command runs (20000 bytes > 3 x 8192 read chunks)
        let (result, _tasks) = run_tracked(
            local_process(),
            "head -c 20000 /dev/zero | tr '\\0' 'x'",
            Some(30),
            CancelToken::new(),
            progress,
        )
        .await;

        // Then every byte was streamed (the progress face is the whole
        // capture) and the settled view keeps the run's head, its elision
        // notice, and its tail
        let updates = updates.lock().unwrap();
        let streamed: String = updates.iter().filter_map(|u| u.text.clone()).collect();
        assert_eq!(streamed.len(), 20000);
        let text = output_text(&result);
        assert!(
            text.starts_with(&"x".repeat(8 * 1024)),
            "the head window survives"
        );
        assert!(text.contains("[Output elided: kept first 8 KiB + last 8 KiB of 20000 bytes"));
        assert!(
            text.ends_with(&"x".repeat(8 * 1024)),
            "the tail window survives"
        );
        assert!(updates.len() > 1, "expected multiple streamed chunks");
    }

    #[tokio::test]
    async fn should_not_split_multibyte_characters_across_chunk_boundaries() {
        // Given a stdout stream whose chunks split a multi-byte character
        // ("世" = E4 B8 96) across the second and third chunk
        let (progress, updates) = record_progress();

        // When the reader forwards the chunks
        let output = read_and_forward(
            Some(ScriptedRead {
                chunks: vec![
                    b"abc".to_vec(),
                    vec![0xE4, 0xB8],
                    [vec![0x96], b"def".to_vec()].concat(),
                ],
            }),
            ToolUpdateKind::Stdout,
            Some(progress),
            None,
        )
        .await
        .expect("read");

        // Then the final output is whole and each streamed chunk is valid
        // UTF-8 with no replacement character. The middle chunk (an
        // incomplete "世") forwards nothing — its bytes ride along until the
        // sequence completes in the next chunk.
        assert_eq!(output, "abc\u{4e16}def");
        let updates = updates.lock().unwrap();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].text.as_deref(), Some("abc"));
        assert_eq!(updates[1].text.as_deref(), Some("\u{4e16}def"));
    }

    #[tokio::test]
    async fn should_error_after_forwarding_the_valid_prefix_when_a_stream_contains_an_invalid_byte()
    {
        // Given a stream whose second chunk carries an invalid UTF-8 byte
        // after a valid prefix
        let (progress, updates) = record_progress();

        // When the reader forwards the chunks
        let result = read_and_forward(
            Some(ScriptedRead {
                chunks: vec![b"abc".to_vec(), vec![0xFF]],
            }),
            ToolUpdateKind::Stdout,
            Some(progress),
            None,
        )
        .await;

        // Then the read fails overall (same error semantics as the old
        // read_to_string baseline) while the valid prefix was still
        // streamed as progress before the failure surfaced
        assert!(result.is_err());
        let updates = updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].text.as_deref(), Some("abc"));
    }

    #[tokio::test]
    async fn should_error_when_the_stream_ends_mid_utf8_sequence() {
        // Given a stream that ends with an incomplete UTF-8 sequence
        // ("世" = E4 B8 96, last byte missing)
        let (progress, updates) = record_progress();

        // When the reader forwards the chunks
        let result = read_and_forward(
            Some(ScriptedRead {
                chunks: vec![b"abc".to_vec(), vec![0xE4, 0xB8]],
            }),
            ToolUpdateKind::Stdout,
            Some(progress),
            None,
        )
        .await;

        // Then the read fails (the trailing incomplete sequence cannot be
        // decoded, matching the old read_to_string error semantics) while
        // the complete prefix was streamed first
        assert!(result.is_err());
        let updates = updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].text.as_deref(), Some("abc"));
    }

    #[tokio::test]
    async fn should_keep_command_silent_when_no_progress_handle_is_wired() {
        // Given a default (no-sink) progress handle
        // When the command runs, the behavior matches the buffered baseline
        let (result, _tasks) = run_tracked(
            local_process(),
            "echo untouched",
            Some(30),
            CancelToken::new(),
            crate::tool::ToolProgressHandle::default(),
        )
        .await;

        // Then the result is unchanged by the unwired handle
        assert!(!result.is_error);
        assert_eq!(output_text(&result), "untouched\n");
    }

    async fn execute_tool(tool: &BashTool, input: serde_json::Value) -> ToolResult {
        let execution = tool.resolve_execution(input).expect("resolve");
        match execution {
            ToolExecution::Runnable { execute, .. } => {
                execute(ExecutableToolContext {
                    approval_metadata: None,
                    wait_registry: None,
                    turn_id: "test-turn".to_string(),
                    tool_call_id: "test-call".to_string(),
                    cancel: CancelToken::new(),
                    progress: crate::tool::ToolProgressHandle::default(),
                    turn_origin: Default::default(),
                    turn_scope: None,
                })
                .await
            }
            ToolExecution::Error(error) => ToolResult::error(error.message),
        }
    }

    fn output_text(result: &ToolResult) -> String {
        match &result.output {
            ToolOutput::Text(text) => text.clone(),
            ToolOutput::Parts(_) => panic!("expected text output"),
        }
    }

    fn extract_task_id(text: &str) -> String {
        text.lines()
            .find_map(|line| line.strip_prefix("task_id: "))
            .expect("output should contain a task_id line")
            .to_string()
    }

    fn test_tool() -> (Arc<TaskManager>, BashTool) {
        let tasks = Arc::new(TaskManager::new());
        let tool = BashTool::new(
            Arc::clone(&tasks),
            "agent-main".to_string(),
            "session-1".to_string(),
            local_process(),
            Vec::new(),
            None,
        );
        (tasks, tool)
    }

    #[test]
    fn should_memorize_the_command_text_rather_than_the_bare_tool_name() {
        let (_tasks, tool) = test_tool();
        let execution = tool
            .resolve_execution(serde_json::json!({ "command": "git status" }))
            .expect("resolve");
        match execution {
            ToolExecution::Runnable { plan, .. } => {
                assert_eq!(plan.approval_rule, "Bash(git status)");
            }
            ToolExecution::Error(e) => panic!("unexpected error: {}", e.message),
        }
    }

    #[test]
    fn should_name_the_shell_to_dedicated_tool_mapping_in_the_description() {
        let (_tasks, tool) = test_tool();
        let description = tool.description();

        // The range-view idiom the model actually types must be named, and
        // its dedicated replacement spelled out with the exact parameters.
        assert!(
            description.contains("sed -n 'A,Bp'"),
            "the line-range idiom must be named verbatim: {description}"
        );
        assert!(
            description.contains("`offset`: A"),
            "the replacement must name offset: {description}"
        );
        assert!(
            description.contains("`limit`: B-A+1"),
            "the replacement must name limit: {description}"
        );
        // The remaining read/edit/search idioms must each name their tool.
        for needle in [
            "`cat` / `head` / `tail`",
            "-> `StrReplace`",
            "-> `Write`",
            "-> `Glob`",
            "-> `Grep`",
        ] {
            assert!(
                description.contains(needle),
                "description must contain {needle:?}: {description}"
            );
        }
    }

    #[test]
    fn should_state_the_output_contract_in_the_bash_description() {
        // Given the Bash tool description
        let (_tasks, tool) = test_tool();
        let description = tool.description();
        // Then it states the bounded view, retention, the handle, and (Bash
        // only) the truncating-pipe prohibition with its reason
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
            description.contains("Never pipe a command through 'tail'/'head'/'sed -n'"),
            "the truncating-pipe prohibition must be stated: {description}"
        );
        assert!(
            description.contains("hides the real exit code"),
            "the prohibition must carry its exit-code reason: {description}"
        );
    }

    #[test]
    fn should_advertise_incremental_background_output_polling_in_the_description() {
        let (_tasks, tool) = test_tool();
        let description = tool.description();

        // The model must learn from the description alone that a running
        // background task's output can be polled mid-run — the capability is
        // invisible otherwise (batch 2's BH4 landing).
        assert!(
            description.contains("poll the running task's latest tail with TaskOutput"),
            "the description must name the mid-run polling affordance: {description}"
        );
    }

    #[tokio::test]
    async fn should_capture_stdout_when_executing_echo_command() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "echo hello",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;
        assert!(!result.is_error);
        assert_eq!(output_text(&result), "hello\n");
    }

    #[tokio::test]
    async fn should_return_error_result_with_exit_code_when_executing_failing_command() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "exit 3",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;
        assert!(result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("Command failed with exit code: 3."),
            "the exit code rides the status line, got: {text}"
        );
    }

    #[tokio::test]
    async fn should_move_sleeping_command_to_background_when_executing_with_short_timeout() {
        // A foreground command that outlives its short timeout is NOT
        // killed — it converts to a background task (ADR-4).
        let (result, tasks) = run_tracked(
            local_process(),
            "sleep 30",
            Some(1),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;
        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("automatically moved to background"),
            "the reason line explains the conversion, got: {text}"
        );
        let task_id = extract_task_id(&text);
        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given a foreground command converted to a background continuation
    /// (the foreground timeout path) whose process stays alive but emits
    /// NOTHING for far past the heartbeat window, when the continuation
    /// runs under a manager with heartbeat detection enabled, then the
    /// task's heartbeat keeps advancing — a silent-but-alive backgrounded
    /// command must never read as stale (the `drive_with_process_heartbeat`
    /// rule the hand-over continuation path forgot, session-f1e24e04
    /// incident: a silent cargo test's dead heartbeat starved the
    /// `TaskOutput` liveness feed and the parent turn's stall watchdog
    /// killed a healthy turn).
    #[tokio::test]
    async fn should_keep_a_backgrounded_task_heartbeat_advancing_while_its_future_is_pending_and_silent()
     {
        // A blocking process double: stays pending (no exit, no output —
        // the writer half is never touched) until the test finishes it.
        let (process, _writer) = BlockingProcess::with_stdout();
        let tasks =
            Arc::new(TaskManager::new().with_heartbeat_interval(Duration::from_millis(200)));

        // Foreground timeout 1s converts the pending, silent run to the
        // background continuation; the re-armed deadline is far away so
        // the continuation stays looping.
        let result = run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "silent build".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(1),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-bg-hb".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;
        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("automatically moved to background"),
            "the foreground timeout converts the run, got: {text}"
        );
        // The continuation REUSES the foreground task id (no new row is
        // registered) — sample liveness through the id the tool result
        // carries.
        let task_id = extract_task_id(&text);

        // When the continuation has run silent for several heartbeat
        // windows, then the heartbeat kept advancing: the manager's
        // liveness listener fires while the run stays pending (the same
        // signal the TaskOutput wait and the stall watchdog consume).
        // Sample through `wait_for_completion_with` — the production
        // liveness consumer — whose 1s wait window lets the ticker beat
        // many times over (window 200ms / beat 50ms).
        let liveness_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count_clone = std::sync::Arc::clone(&liveness_count);
        tasks.set_liveness_listener(Some(Arc::new(move |_task_id| {
            count_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));
        let wait_result = tasks.wait_for_completion_with(&task_id, 1, None).await;
        assert_eq!(
            wait_result,
            crate::task::WaitResult::TimedOut,
            "the silent process must still be pending after the wait window"
        );
        assert!(
            liveness_count.load(std::sync::atomic::Ordering::SeqCst) >= 2,
            "a silent-but-alive backgrounded command must keep its heartbeat advancing \
             (the liveness feed the TaskOutput wait and the stall watchdog consume); \
             liveness reports: {}",
            liveness_count.load(std::sync::atomic::Ordering::SeqCst)
        );

        // Cleanup: finish the process and stop the row.
        process.finish(0);
        tasks.stop(&task_id);
    }

    /// Run a script through the tracked foreground runner under `sh -c`.
    async fn run_script(script: &str, timeout: Option<u64>) -> (ToolResult, Arc<TaskManager>) {
        run_tracked(
            local_process(),
            script,
            timeout,
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await
    }

    /// 1.5 MB of 'a' (finite, instant) followed by a marker line.
    const BIG_OUTPUT_SCRIPT: &str = "head -c 1500000 /dev/zero | tr '\\0' 'a'; echo END";

    #[tokio::test]
    async fn should_keep_the_last_bytes_and_disclose_the_dropped_count_when_output_exceeds_the_cap()
    {
        // Given a command printing 1,500,004 bytes
        let (result, _tasks) = run_script(BIG_OUTPUT_SCRIPT, Some(30)).await;

        // When it settles
        let text = output_text(&result);

        // Then the loss is disclosed in two layers, in order: the capture
        // layer's notice (the 1 MiB foreground window dropped the head), then
        // the view layer's notice (the window is over the model budget, so
        // its middle is elided too) — and the run's end always survives
        let (capture_line, view_text) = text.split_once('\n').expect("the capture notice line");
        let total = 1_500_004usize;
        let kept = MAX_FOREGROUND_OUTPUT_BYTES;
        assert_eq!(
            capture_line,
            format!(
                "[Output truncated: kept the last {kept} bytes, dropped {} bytes from the start]",
                total - kept
            )
        );
        // And the view layer discloses its own elision over the retained
        // window — and whatever the window's tail holds (it starts at the
        // only newline in reach, the "END" marker line) survives to the end
        assert!(
            view_text.contains("[Output elided: kept first "),
            "the view discloses its own elision over the retained window"
        );
        assert!(
            view_text.ends_with("END\n"),
            "the run's last line survives the view"
        );
        assert!(
            view_text.len() < kept,
            "the view is shorter than the capture it bounds"
        );
    }

    #[tokio::test]
    async fn should_leave_the_output_untouched_when_it_stays_under_the_cap() {
        // Given a command printing well under both the cap and the view budget
        let (result, _tasks) = run_script("head -c 10000 /dev/zero | tr '\\0' 'b'", Some(30)).await;

        // Then the output is exactly the bytes written, no disclosure
        assert_eq!(output_text(&result), "b".repeat(10_000));
    }

    #[tokio::test]
    async fn should_keep_a_capture_that_fits_the_budget_intact_under_the_view() {
        // Given a command printing 16000 bytes — under the cap AND under the
        // 16 KiB view budget
        let (result, _tasks) = run_script("head -c 16000 /dev/zero | tr '\\0' 'c'", Some(30)).await;

        // Then the view layer is zero-touch: the output is byte-identical
        assert_eq!(output_text(&result), "c".repeat(16_000));
    }

    #[tokio::test]
    async fn should_order_stdout_and_stderr_by_arrival_when_both_streams_write() {
        // Given a command alternating streams with gaps longer than pipe latency
        let (result, _tasks) = run_script(
            "echo one; sleep 0.3; echo two >&2; sleep 0.3; echo three",
            Some(30),
        )
        .await;

        // Then the merged text follows arrival order with no markers
        assert_eq!(output_text(&result), "one\ntwo\nthree\n");
    }

    #[tokio::test]
    async fn should_match_the_previous_output_byte_for_byte_when_only_one_stream_writes() {
        // Given commands writing a single stream (with and without trailing newline)
        for (script, expected) in [
            ("printf 'out-no-newline'", "out-no-newline"),
            ("printf 'out\\n'", "out\n"),
            ("printf 'err-no-newline' >&2", "err-no-newline"),
            ("printf 'err\\n' >&2", "err\n"),
        ] {
            let (result, _tasks) = run_script(script, Some(30)).await;

            // Then the output is exactly the written bytes: no separator, no marker
            assert_eq!(output_text(&result), expected, "script: {script}");
        }
    }

    /// Given a command whose output overflows the cap and is fully consumed
    /// by the foreground window before the timeout fires, when the run then
    /// outlives the foreground limit and converts to a background task, then
    /// the moved-to-background result's `foreground_output` section carries
    /// the truncation disclosure. The overflow data comes from the test's own
    /// writer half (an in-memory duplex, not a real `head -c` pipeline) and
    /// the conversion only fires after the progress stream confirms every
    /// byte was consumed — under a loaded CI this stays as fast as the real
    /// output path, instead of racing a real process's 1.5 MB inside 2 s.
    #[tokio::test]
    async fn should_disclose_dropped_bytes_in_the_moved_to_background_result() {
        use tokio::io::AsyncWriteExt;

        // Given a blocking process whose stdout the test feeds by hand
        let (process, mut writer) = BlockingProcess::with_stdout();
        let (progress, updates) = record_progress();
        let tasks = Arc::new(TaskManager::new());
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "big build".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(2),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-big-bg".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        // When the test writes 1.5 MB of 'a' plus a marker line — the same
        // byte count the settled-path truncation test pins — then waits
        // until the progress stream has carried ALL of it, every byte is
        // already inside the foreground window's MergedOutput (the loop
        // pushes to it before sending progress, on the same task).
        let data = "a".repeat(1_500_000);
        let marker = "END\n";
        writer.write_all(data.as_bytes()).await.unwrap();
        writer.write_all(marker.as_bytes()).await.unwrap();
        let mut seen = 0;
        let all_consumed = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                seen = updates
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|update| update.text.as_deref().map_or(0, str::len))
                    .sum::<usize>();
                (seen >= data.len() + marker.len()).then_some(())
            },
        )
        .await;
        assert!(
            all_consumed.is_ok(),
            "the foreground window must consume the full overflow before the \
             conversion; consumed {seen} of {} bytes",
            data.len() + marker.len()
        );

        // And the 2s foreground timeout converts the still-running run to a
        // background task whose result discloses the dropped bytes.
        let result = run.await.unwrap();
        let text = output_text(&result);

        assert!(
            text.contains("automatically moved to background"),
            "got: {text}"
        );
        assert!(
            text.contains("foreground_output:\n[Output truncated: kept the last"),
            "got head: {}",
            &text[..text.len().min(600)]
        );
        tasks.stop(&extract_task_id(&text));
    }

    /// Given a successful command with stdout, When it settles, Then the
    /// model sees the captured stdout as plain text — no JSON envelope
    /// (TS `foregroundCompletionResult` → `builder.ok`, bash.ts:475-476:
    /// with captured output the ok message is not appended,
    /// result-builder.ts:110-121; audit P2-2).
    #[tokio::test]
    async fn should_return_plain_text_output_when_the_command_succeeds() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "echo hello-v3",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert!(!result.is_error);
        let text = output_text(&result);
        assert_eq!(text, "hello-v3\n");
        assert!(!text.contains("exitCode"), "no JSON keys, got: {text}");
        assert!(!text.contains('{'), "no JSON envelope, got: {text}");
    }

    /// Given a successful command that produces no output, When it settles,
    /// Then the output is the TS placeholder `Command executed successfully.`
    /// (bash.ts:476 — `builder.ok('Command executed successfully.')` appends
    /// the message only when nothing was captured, result-builder.ts:111-121).
    #[tokio::test]
    async fn should_report_success_placeholder_when_the_command_produces_no_output() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "true",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert!(!result.is_error);
        assert_eq!(output_text(&result), "Command executed successfully.");
    }

    /// Given a failing command (exit 3, no output), When it settles, Then the
    /// output carries the exit-code status lines and the result is an error
    /// (bash.ts:477-481: placeholder `Process exited with code N` when the
    /// builder is empty, then the `Command failed with exit code: N.` label).
    #[tokio::test]
    async fn should_report_the_exit_code_in_plain_text_when_the_command_fails() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "exit 3",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert!(result.is_error);
        assert_eq!(
            output_text(&result),
            "Process exited with code 3\nCommand failed with exit code: 3."
        );
    }

    #[tokio::test]
    async fn should_run_in_the_given_directory_when_executing_command_with_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let tasks = Arc::new(TaskManager::new());
        let result = run_foreground_tracked(RunForegroundTrackedInputs {
            process: local_process(),
            command: "pwd".to_string(),
            cwd: Some(tmp.path().to_path_buf()),
            foreground_timeout_secs: Some(30),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-cwd".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;
        assert!(!result.is_error);
        // `pwd` reports the canonical path; on macOS the temp dir may live
        // under `/var` while canonicalization resolves it to `/private/var`.
        let expected = tmp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| tmp.path().to_path_buf());
        assert_eq!(output_text(&result), format!("{}\n", expected.display()));
    }

    /// Given the Bash tool bound to the session workdir, When a command runs
    /// without a `cwd` argument, Then it executes in the session workdir —
    /// not the engine process's cwd (TS parity: `effectiveCwd =
    /// args.cwd ?? this.cwd`, bash.ts:322; audit P0-1).
    #[tokio::test]
    async fn should_run_in_the_session_workdir_when_no_cwd_is_given() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("cwd-marker.txt"), "x").unwrap();
        let tasks = Arc::new(TaskManager::new());
        let tool = BashTool::new(
            Arc::clone(&tasks),
            "agent-main".to_string(),
            "session-1".to_string(),
            local_process(),
            Vec::new(),
            Some(tmp.path().to_path_buf()),
        );

        let result = execute_tool(&tool, serde_json::json!({ "command": "ls" })).await;

        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("cwd-marker.txt"),
            "expected the session workdir listing, got: {text}"
        );
    }

    /// Given the Bash tool bound to a session default workdir, When the model
    /// supplies an explicit `cwd`, Then the model-supplied directory wins
    /// over the session default.
    #[tokio::test]
    async fn should_prefer_the_model_supplied_cwd_over_the_session_default() {
        let tmp_default = tempfile::tempdir().unwrap();
        std::fs::write(tmp_default.path().join("default-marker.txt"), "x").unwrap();
        let tmp_explicit = tempfile::tempdir().unwrap();
        std::fs::write(tmp_explicit.path().join("explicit-marker.txt"), "x").unwrap();
        let tasks = Arc::new(TaskManager::new());
        let tool = BashTool::new(
            Arc::clone(&tasks),
            "agent-main".to_string(),
            "session-1".to_string(),
            local_process(),
            Vec::new(),
            Some(tmp_default.path().to_path_buf()),
        );

        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "ls",
                "cwd": tmp_explicit.path().display().to_string(),
            }),
        )
        .await;

        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("explicit-marker.txt"),
            "expected the model-supplied cwd listing, got: {text}"
        );
        assert!(
            !text.contains("default-marker.txt"),
            "the session default must not win over the model-supplied cwd, got: {text}"
        );
    }

    #[tokio::test]
    async fn should_run_command_in_foreground_when_run_in_background_is_not_set() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(&tool, serde_json::json!({ "command": "echo foreground" })).await;
        assert!(!result.is_error);
        assert!(output_text(&result).contains("foreground"));
        // B7: a foreground run registers a FOREGROUND task row (the
        // detachable-tracking seam) — detached=false, and it settles with
        // the command instead of dangling as Running.
        let listed = tasks.list();
        assert_eq!(listed.len(), 1, "one foreground task row");
        assert!(!listed[0].detached);
        assert_eq!(listed[0].status, TaskStatus::Completed { exit_code: 0 });
    }

    #[tokio::test]
    async fn should_run_command_in_background_when_run_in_background_is_true() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "echo background hello",
                "run_in_background": true,
                "description": "say hi in the background"
            }),
        )
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));

        let task = tasks.get(&task_id).expect("task is registered");
        assert_eq!(task.status, TaskStatus::Running);
        assert_eq!(task.description, "say hi in the background");

        assert_eq!(
            tasks.wait_for_completion(&task_id, 10).await,
            WaitResult::Completed
        );
        let task = tasks.get(&task_id).unwrap();
        assert_eq!(task.status, TaskStatus::Completed { exit_code: 0 });
        let output = tasks.output(&task_id).unwrap();
        assert!(
            output.full_output.contains("background hello"),
            "task output should contain the command stdout, was: {}",
            output.full_output
        );
    }

    #[tokio::test]
    async fn should_return_task_id_when_running_in_background() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "echo hi",
                "run_in_background": true,
                "description": "echo hi"
            }),
        )
        .await;

        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(text.contains("task_id: task-"), "{text}");
        let task_id = extract_task_id(&text);
        assert!(
            tasks.get(&task_id).is_some(),
            "task {task_id} must be tracked"
        );
        assert!(text.contains("status: running"), "{text}");
    }

    #[tokio::test]
    async fn should_use_custom_description_when_provided_for_background_task() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "echo hello",
                "run_in_background": true,
                "description": "custom background description"
            }),
        )
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));
        assert_eq!(
            tasks.get(&task_id).unwrap().description,
            "custom background description"
        );
    }

    /// Given a directly backgrounded command, when the run starts, then the
    /// task row carries the process identity fingerprint right away (US14.1
    /// — the startup orphan sweep cannot verify a fingerprint-less archive).
    #[tokio::test]
    async fn should_attach_a_fingerprint_when_a_command_starts_in_background() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 30",
                "run_in_background": true,
                "description": "sleep for the test"
            }),
        )
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));

        // The fingerprint must be attached while the child is still alive —
        // poll briefly rather than assume it beats the (still sleeping) run.
        let task = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .get(&task_id)
                    .filter(|task| task.fingerprint.is_some())
            },
        )
        .await
        .expect("background process tasks must carry the identity fingerprint (US14.1)");

        // The fingerprint is self-consistent and matches the live child.
        assert!(task.fingerprint.is_some());
        let fp = task.fingerprint.unwrap();
        assert!(fp.pid > 0, "the pid must be the real child pid");
        #[cfg(unix)]
        {
            assert_eq!(fp.pgid, fp.pid, "the spawned child leads its own group");
            let probe = mirri_os::probe_process(fp.pid).expect("probe the live child");
            assert!(probe.alive, "the fingerprinted child is still running");
            assert_eq!(probe.start_ticks, Some(fp.start_ticks));
        }

        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given a foreground command that hits its timeout and converts to a
    /// background task, when the conversion happens, then the converted
    /// task's archive carries the fingerprint too (US14.1: the foreground
    /// attach makes every conversion path fingerprinted).
    #[tokio::test]
    async fn should_carry_the_fingerprint_when_a_foreground_timeout_moves_the_run_to_background() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({ "command": "sleep 30", "timeout": 1 }),
        )
        .await;

        assert!(!result.is_error);
        let text = output_text(&result);
        assert!(
            text.contains("automatically moved to background"),
            "got: {text}"
        );
        let task_id = extract_task_id(&text);

        let task = tasks.get(&task_id).expect("task registered");
        assert!(
            task.fingerprint.is_some(),
            "the converted archive must carry the identity fingerprint (US14.1)"
        );
        let fp = task.fingerprint.unwrap();
        assert!(fp.pid > 0);
        #[cfg(unix)]
        assert_eq!(fp.pgid, fp.pid);

        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given a directly backgrounded command that keeps producing output,
    /// when the task is still Running, then the task row already carries the
    /// latest tail — every merged chunk lands while the run is live (BH4,
    /// B-ADR-15), not only at settlement. The data comes from the test's own
    /// writer half (an in-memory duplex, not a real process) so the chunks
    /// arrive deterministically without racing a real producer.
    #[tokio::test]
    async fn should_show_tail_output_while_a_directly_started_background_task_is_running() {
        use tokio::io::AsyncWriteExt;

        // Given a blocking process whose stdout the test feeds by hand
        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let result = start_background_command(StartBackgroundCommandInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "big build".to_string(),
            cwd: None,
            timeout_secs: None,
            lifetime_exempt: false,
            description: "tail while running".to_string(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            dispatcher: "agent-main".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));

        // When the test writes a first chunk, then the running row must
        // consume it — no settlement exists yet (the child is still alive
        // and the stream is still open).
        writer.write_all(b"chunk-one\n").await.unwrap();
        let saw_first = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .output(&task_id)
                    .filter(|output| output.full_output.contains("chunk-one"))
                    .map(|_| ())
            },
        )
        .await;
        assert!(
            saw_first.is_ok(),
            "the running row must carry the first chunk, was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );

        // And a later chunk keeps landing while the task is STILL Running —
        // the row's tail advances without waiting for the settle.
        writer.write_all(b"chunk-two\n").await.unwrap();
        let saw_tail = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .output(&task_id)
                    .filter(|output| output.full_output.contains("chunk-one\nchunk-two"))
                    .map(|_| ())
            },
        )
        .await;
        assert!(
            saw_tail.is_ok(),
            "the running row must carry the latest tail, was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Running,
            "the tail must be visible BEFORE the settlement"
        );

        // Cleanup: finish the process, end the stream, let the row settle.
        process.finish(0);
        drop(writer);
        assert_eq!(
            tasks.wait_for_completion(&task_id, 5).await,
            WaitResult::Completed
        );
    }

    /// Given a directly backgrounded command whose output already landed
    /// per-chunk while it ran, when the run settles, then the task row's
    /// output is not duplicated — the background runner returns empty
    /// stdout/stderr after streaming (BH4's narrow de-dup fix, the settled
    /// Bash-tool counterpart of the post-detach continuation's empty triple),
    /// so the settlement append is a no-op.
    #[tokio::test]
    async fn should_not_duplicate_output_when_a_background_task_settles() {
        use tokio::io::AsyncWriteExt;

        // Given a blocking process whose stdout the test feeds by hand
        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let result = start_background_command(StartBackgroundCommandInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "settling build".to_string(),
            cwd: None,
            timeout_secs: None,
            lifetime_exempt: false,
            description: "settle without duplicates".to_string(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            dispatcher: "agent-main".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));

        // And the whole payload has already landed on the running row.
        writer.write_all(b"unique-payload\n").await.unwrap();
        let landed = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .output(&task_id)
                    .filter(|output| output.full_output.contains("unique-payload"))
                    .map(|_| ())
            },
        )
        .await;
        assert!(
            landed.is_ok(),
            "the payload must land before the settle, was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );

        // When the run settles (the child exits 0, the stream ends)
        process.finish(0);
        drop(writer);
        assert_eq!(
            tasks.wait_for_completion(&task_id, 10).await,
            WaitResult::Completed
        );

        // Then the settled row's output carries the payload exactly once.
        let output = tasks.output(&task_id).unwrap().full_output;
        assert_eq!(output, "unique-payload\n", "no duplication at settle");
    }

    #[tokio::test]
    async fn should_fall_back_to_command_preview_description_when_background_description_missing() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "echo hello",
                "run_in_background": true
            }),
        )
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));
        assert_eq!(tasks.get(&task_id).unwrap().description, "Bash: echo hello");
    }

    #[tokio::test]
    async fn should_not_timeout_when_disable_timeout_is_set() {
        let (_, tool) = test_tool();
        // `timeout: 1` would kill `sleep 2`; disable_timeout must skip the
        // deadline entirely (the command is allowed to finish at ~2s).
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 2",
                "timeout": 1,
                "disable_timeout": true
            }),
        )
        .await;

        assert!(!result.is_error);
        // `sleep 2` produced no output: the TS success placeholder.
        assert_eq!(output_text(&result), "Command executed successfully.");
    }

    /// Given a foreground command that hits its timeout, when the deadline
    /// passes, then it is NOT killed — it is moved to a background task with
    /// the reason spelled out and the no-polling guidance kept (ADR-4: the
    /// foreground timeout auto-backgrounds instead of killing).
    #[tokio::test]
    async fn should_move_foreground_timeout_to_background_task_instead_of_killing() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "echo started && sleep 30",
                "timeout": 1
            }),
        )
        .await;

        assert!(!result.is_error);
        let text = output_text(&result);
        let task_id = extract_task_id(&text);
        // The message says why and what to do (auto-notify, no polling).
        assert!(
            text.contains("automatically moved to background"),
            "message should explain the reason, got: {text}"
        );
        assert!(
            text.contains("only completion signal") && text.contains("never wait"),
            "message should keep the no-blocking-wait guidance, got: {text}"
        );
        // The task row is detached (a real background task), still running.
        let task = tasks.get(&task_id).expect("task registered");
        assert!(
            task.detached,
            "timed-out foreground run becomes a background task"
        );
        assert_eq!(task.status, crate::task::TaskStatus::Running);

        // Cleanup: stop the still-running task.
        tasks.stop(&task_id);
    }

    /// Given a foreground command that timed out into a background task, when
    /// the user stops the background task, then the run settles `Stopped`
    /// (D-63 — the TaskStop signal really kills the child, not just flips the
    /// row, and the row is never left dangling as `Running`).
    #[tokio::test]
    async fn should_kill_backgrounded_run_when_taskstop_fires() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({ "command": "sleep 300", "timeout": 1 }),
        )
        .await;
        let task_id = extract_task_id(&output_text(&result));

        // When the user stops the background task (D-63 signal)...
        tasks.stop(&task_id);

        // Then the run settles stopped (not dangling running).
        mirri_test_support::wait_for::wait_for_async(
            std::time::Duration::from_secs(30),
            std::time::Duration::from_millis(50),
            || {
                tasks
                    .get(&task_id)
                    .filter(|task| task.status.is_terminal())
                    .map(|_| ())
            },
        )
        .await
        .expect("TaskStop settles the backgrounded run");
        assert!(
            matches!(
                tasks.get(&task_id).map(|task| task.status),
                Some(crate::task::TaskStatus::Stopped)
            ),
            "TaskStop settles the backgrounded run"
        );
    }

    /// Given `disable_timeout` on a foreground run, when the run would
    /// otherwise outlive a deadline, then no deadline is armed at all — the
    /// run is never killed by timeout (disable removes the foreground AND the
    /// would-be re-armed background deadline alike).
    #[tokio::test]
    async fn should_not_arm_second_deadline_when_disable_timeout_is_set() {
        let (_tasks, tool) = test_tool();
        // `timeout: 1` would move `sleep 2` to the background; disable_timeout
        // must skip the deadline entirely so the command completes normally.
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 2",
                "timeout": 1,
                "disable_timeout": true
            }),
        )
        .await;

        assert!(!result.is_error);
        // `sleep 2` produced no output: the TS success placeholder.
        assert_eq!(output_text(&result), "Command executed successfully.");
    }

    /// Given `exempt_lifetime` on a background run, when the task registers,
    /// then the row carries the lifetime exemption AND the command actually
    /// runs as a stoppable detached background task (the exemption must not
    /// bypass the signal wiring, capacity slot, or the running child —
    /// US14.4 lifts only the age-based ceiling).
    #[tokio::test]
    async fn should_stamp_the_lifetime_exemption_on_a_background_run() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 30",
                "run_in_background": true,
                "exempt_lifetime": true
            }),
        )
        .await;

        assert!(!result.is_error, "{}", output_text(&result));
        let task_id = extract_task_id(&output_text(&result));
        // The row is exempt, detached, and Running (the child is live).
        let task = tasks.get(&task_id).expect("task is registered");
        assert!(
            task.lifetime_exempt,
            "the exempt dispatch must stamp the registration"
        );
        assert!(task.detached, "the exempt run is still a background task");
        assert_eq!(task.status, TaskStatus::Running);

        // Cleanup: the stop must REALLY kill the child (the signal wiring
        // is intact) — an exemption must never orphan the process.
        tasks.stop(&task_id);
        assert_eq!(
            tasks.wait_for_completion(&task_id, 5).await,
            crate::task::WaitResult::Completed,
            "the exempt background run must be stoppable (signal wired)"
        );
    }

    /// Given a background run without `exempt_lifetime`, when the task
    /// registers, then the row stays under the ceiling (the default false —
    /// the exemption is an explicit opt-in, never a silent default).
    #[tokio::test]
    async fn should_keep_a_background_run_under_the_ceiling_when_the_flag_is_absent() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 30",
                "run_in_background": true
            }),
        )
        .await;

        assert!(!result.is_error, "{}", output_text(&result));
        let task_id = extract_task_id(&output_text(&result));
        assert!(
            !tasks.get(&task_id).unwrap().lifetime_exempt,
            "an ordinary background task must stay under the lifetime ceiling"
        );

        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given `exempt_lifetime` on a foreground run that converts to a
    /// background task (the foreground timeout), when the conversion
    /// happens, then the converted row keeps the exemption (the stamp
    /// happened at registration; the conversion carries it untouched).
    #[tokio::test]
    async fn should_carry_the_lifetime_exemption_when_a_foreground_run_converts() {
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 30",
                "timeout": 1,
                "exempt_lifetime": true
            }),
        )
        .await;

        assert!(!result.is_error, "{}", output_text(&result));
        let task_id = extract_task_id(&output_text(&result));
        let task = tasks.get(&task_id).expect("task is registered");
        assert!(
            task.lifetime_exempt,
            "the converted row must keep the exemption stamped at registration"
        );

        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given the re-arm resolution, when a timed-out run converts, then the
    /// continuation's deadline is the background semantics (default 600,
    /// explicit ≤86400 honored, disable → no second deadline at all).
    #[test]
    fn should_rearm_the_background_deadline_when_a_run_moves_to_background() {
        use std::time::Duration;
        assert_eq!(rearmed_deadline(Some(600)), Some(Duration::from_secs(600)));
        assert_eq!(
            rearmed_deadline(Some(1200)),
            Some(Duration::from_secs(1200))
        );
        assert_eq!(rearmed_deadline(None), None);
    }

    #[tokio::test]
    async fn should_set_no_color_and_term_dumb_in_environment() {
        let (result, _tasks) = run_tracked(
            local_process(),
            "printf '%s|%s|%s|%s' \"$NO_COLOR\" \"$TERM\" \"$GIT_TERMINAL_PROMPT\" \"$SHELL\"",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert!(!result.is_error);
        let expected_git = std::env::var("GIT_TERMINAL_PROMPT").unwrap_or_else(|_| "0".to_string());
        let expected_shell = std::env::var("SHELL").unwrap_or_default();
        assert_eq!(
            output_text(&result),
            format!("1|dumb|{expected_git}|{expected_shell}")
        );
    }

    #[tokio::test]
    async fn should_close_stdin_to_prevent_interactive_hang() {
        // `cat` with no arguments blocks forever reading stdin; with stdin
        // closed it sees immediate EOF and exits 0. If stdin were left piped
        // open, this would hang until the 5s timeout (a nonzero exit).
        let (result, _tasks) = run_tracked(
            local_process(),
            "cat",
            Some(5),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert!(!result.is_error);
        // `cat` saw immediate EOF and produced no output: the placeholder.
        assert_eq!(output_text(&result), "Command executed successfully.");
    }

    #[tokio::test]
    async fn should_kill_command_and_report_cancelled_when_cancel_token_fires() {
        let cancel = CancelToken::new();
        let cancel_handle = cancel.clone();
        let tasks = Arc::new(TaskManager::new());
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: local_process(),
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel,
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        // Cancel only once the run has provably registered its foreground
        // row — the mid-flight window this test is about — instead of
        // betting that 300ms of wall clock gets there. The spawn always
        // precedes the run's select loop, so the cancel arm below kills a
        // child that exists by the time the token is observed.
        mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .iter()
                    .any(|task| task.status == TaskStatus::Running && !task.detached)
                    .then_some(())
            },
        )
        .await
        .expect("the foreground row registers before the cancel");
        cancel_handle.cancel();

        let result = run.await.expect("the run joins");

        assert!(result.is_error);
        let text = output_text(&result);
        assert!(text.contains("command cancelled"), "got: {text}");
        assert!(
            text.contains("Command failed with exit code: -1."),
            "got: {text}"
        );
    }

    #[test]
    fn should_default_to_60_second_timeout() {
        // The default timeout constant must be 60 seconds (aligned with TS engine).
        assert_eq!(DEFAULT_TIMEOUT_SECS, 60);

        // When the input omits "timeout", the resolver falls back to the default.
        assert_eq!(resolve_timeout_secs(None), 60);
    }

    #[test]
    fn should_cap_timeout_at_300_seconds_when_timeout_exceeds_max() {
        // The maximum timeout constant must be 300 seconds (aligned with TS engine).
        assert_eq!(MAX_TIMEOUT_SECS, 300);

        // Values above 300 are clamped down to 300.
        assert_eq!(resolve_timeout_secs(Some(99999)), 300);

        // Values at or below 300 pass through unchanged.
        assert_eq!(resolve_timeout_secs(Some(300)), 300);
        assert_eq!(resolve_timeout_secs(Some(45)), 45);
    }

    #[test]
    fn should_use_background_default_timeout_when_background_request_omits_timeout() {
        // Given a background request without an explicit timeout
        let input = parse_input(&serde_json::json!({
            "command": "cargo test --workspace",
            "run_in_background": true
        }))
        .expect("parse");

        // When the effective timeout is resolved
        // Then the background default (600s, TS `DEFAULT_BACKGROUND_TIMEOUT_S`) applies
        assert_eq!(
            effective_timeout_secs(&input),
            EffectiveTimeout::Background(600)
        );
    }

    #[test]
    fn should_honor_long_explicit_timeout_for_background_request() {
        // Given a background request with an explicit timeout above the old
        // foreground cap
        let input = parse_input(&serde_json::json!({
            "command": "cargo test --workspace",
            "run_in_background": true,
            "timeout": 1200
        }))
        .expect("parse");

        // When the effective timeout is resolved
        // Then it passes through (no 300s clamp on background runs)
        assert_eq!(
            effective_timeout_secs(&input),
            EffectiveTimeout::Background(1200)
        );
    }

    #[test]
    fn should_keep_foreground_semantics_unchanged_for_background_timeout_fix() {
        // Given a foreground request without an explicit timeout
        let foreground = parse_input(&serde_json::json!({ "command": "echo hi" })).expect("parse");
        // Then the foreground default (60s) still applies
        assert_eq!(
            effective_timeout_secs(&foreground),
            EffectiveTimeout::Foreground(60)
        );

        // Given a foreground request with an over-cap timeout
        let clamped = parse_input(&serde_json::json!({ "command": "echo hi", "timeout": 600 }))
            .expect("parse");
        // Then it is still clamped to the foreground max (300s)
        assert_eq!(
            effective_timeout_secs(&clamped),
            EffectiveTimeout::Foreground(300)
        );

        // Given a request with disable_timeout set
        let disabled = parse_input(&serde_json::json!({
            "command": "cargo test --workspace",
            "run_in_background": true,
            "disable_timeout": true
        }))
        .expect("parse");
        // Then no deadline is armed at all
        assert_eq!(
            effective_timeout_secs(&disabled),
            EffectiveTimeout::Disabled
        );
    }

    #[tokio::test]
    async fn should_reject_background_timeout_above_86400_seconds() {
        // Given a background request whose timeout exceeds the background cap
        let (tasks, tool) = test_tool();
        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "sleep 100000",
                "run_in_background": true,
                "timeout": 86401
            }),
        )
        .await;

        // Then the request is rejected with the cap message (TS parity: the
        // schema refuses rather than clamping)
        assert!(result.is_error);
        assert_eq!(
            output_text(&result),
            "timeout must be ≤ 86400s (background)"
        );
        // And no task was spawned
        assert!(tasks.list().is_empty());
    }
    // -------------------------------------------------------------------------
    // T-13a-3: injected process provider (zero-IO injection)
    // -------------------------------------------------------------------------

    /// A scripted [`mirri_os::DynChildProcess`] double: fixed stdout/stderr
    /// streams and exit code, no real OS process.
    struct ScriptedChild {
        exit_code: i32,
        stdout: Option<mirri_os::DynChildStream>,
        stderr: Option<mirri_os::DynChildStream>,
    }

    impl mirri_os::DynChildProcess for ScriptedChild {
        fn take_stdin(&mut self) {}

        fn take_stdout(&mut self) -> Option<mirri_os::DynChildStream> {
            self.stdout.take()
        }

        fn take_stderr(&mut self) -> Option<mirri_os::DynChildStream> {
            self.stderr.take()
        }

        fn wait(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<i32>> {
            let exit_code = self.exit_code;
            Box::pin(async move { Ok(exit_code) })
        }

        fn kill(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<()>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// A scripted [`mirri_os::DynOsProcess`] double recording every exec and
    /// returning a [`ScriptedChild`] with the configured output and exit
    /// code (T-13a-3).
    struct ScriptedProcess {
        exit_code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
        execs: StdMutex<Vec<String>>,
    }

    impl ScriptedProcess {
        fn new(exit_code: i32, stdout: Vec<u8>, stderr: Vec<u8>) -> Arc<Self> {
            Arc::new(Self {
                exit_code,
                stdout,
                stderr,
                execs: StdMutex::new(Vec::new()),
            })
        }
    }

    impl mirri_os::DynOsProcess for ScriptedProcess {
        fn exec<'a>(
            &'a self,
            cmd: &'a str,
            args: &'a [&'a str],
            _opts: &'a ExecOptions,
        ) -> mirri_os::DynProcessFuture<'a, anyhow::Result<Box<dyn mirri_os::DynChildProcess>>>
        {
            Box::pin(async move {
                self.execs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!("{cmd} {}", args.join(" ")));
                let child: Box<dyn mirri_os::DynChildProcess> = Box::new(ScriptedChild {
                    exit_code: self.exit_code,
                    stdout: Some(Box::new(std::io::Cursor::new(self.stdout.clone()))),
                    stderr: Some(Box::new(std::io::Cursor::new(self.stderr.clone()))),
                });
                Ok(child)
            })
        }
    }

    /// Given the Bash tool holding an injected fake process that exits 1
    /// with scripted stdout/stderr, When a foreground command executes, Then
    /// the result is the plain-text captured output (stdout, then stderr)
    /// plus the failure status line, and the exec went through the injected
    /// provider (T-13a-3).
    #[tokio::test]
    async fn should_report_failure_payload_when_the_injected_process_exits_nonzero() {
        let tasks = Arc::new(TaskManager::new());
        let process = ScriptedProcess::new(1, b"out line\n".to_vec(), b"err line\n".to_vec());
        let tool = BashTool::new(
            Arc::clone(&tasks),
            "agent-main".to_string(),
            "session-1".to_string(),
            Arc::clone(&process) as Arc<dyn DynOsProcess>,
            Vec::new(),
            None,
        );

        let result = execute_tool(
            &tool,
            serde_json::json!({
                "command": "boom"
            }),
        )
        .await;

        assert!(result.is_error, "a nonzero exit is an error result");
        assert_eq!(
            output_text(&result),
            "out line\nerr line\nCommand failed with exit code: 1."
        );

        let execs = process.execs.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            execs.as_slice(),
            ["sh -c boom".to_string()],
            "the exec must go through the injected provider"
        );
    }

    // -------------------------------------------------------------------------
    // B7 R2: the detachable foreground runner (D-3/D-4)
    // -------------------------------------------------------------------------

    /// Run one foreground command through the detachable tracked runner
    /// against the engine-default local process, returning the result plus
    /// the (fresh) task manager the run registered under — the ported
    /// settled-path tests' shared bed (they used to call run_bash_command
    /// directly; the tracked runner is the only foreground path now).
    async fn run_tracked(
        process: Arc<dyn DynOsProcess>,
        command: &str,
        timeout_secs: Option<u64>,
        cancel: CancelToken,
        progress: ToolProgressHandle,
    ) -> (ToolResult, Arc<TaskManager>) {
        let tasks = Arc::new(TaskManager::new());
        let result = run_foreground_tracked(RunForegroundTrackedInputs {
            process,
            command: command.to_string(),
            cwd: None,
            foreground_timeout_secs: timeout_secs,
            background_rearm_secs: timeout_secs.map(|_| 600),
            lifetime_exempt: false,
            cancel,
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-test".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;
        (result, tasks)
    }

    /// A blocking [`mirri_os::DynChildProcess`] double: the stdout stream
    /// stays open until the test drops its writer half, and the exit code
    /// stays pending until the test resolves it through the process double
    /// (the "still-running process" the detach tests must keep alive).
    struct BlockingChild {
        stdout: Option<mirri_os::DynChildStream>,
        stderr: Option<mirri_os::DynChildStream>,
        exit: Arc<StdMutex<Option<i32>>>,
        gate: Arc<tokio::sync::Notify>,
        killed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl mirri_os::DynChildProcess for BlockingChild {
        fn take_stdin(&mut self) {}

        fn take_stdout(&mut self) -> Option<mirri_os::DynChildStream> {
            self.stdout.take()
        }

        fn take_stderr(&mut self) -> Option<mirri_os::DynChildStream> {
            self.stderr.take()
        }

        fn wait(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<i32>> {
            let exit = Arc::clone(&self.exit);
            let gate = Arc::clone(&self.gate);
            Box::pin(async move {
                loop {
                    if let Some(exit_code) = *exit.lock().unwrap_or_else(|e| e.into_inner()) {
                        return Ok(exit_code);
                    }
                    gate.notified().await;
                }
            })
        }

        fn kill(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<()>> {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    /// A scripted [`mirri_os::DynOsProcess`] double whose child blocks
    /// until the test resolves the exit code — the detachable-runner
    /// counterpart of [`ScriptedProcess`].
    struct BlockingProcess {
        /// The stream slot the (single) exec takes from — the test hands
        /// the duplex reader half in at construction and keeps the writer.
        stdout: StdMutex<Option<mirri_os::DynChildStream>>,
        exit: Arc<StdMutex<Option<i32>>>,
        gate: Arc<tokio::sync::Notify>,
        /// Observable kill: set by the child's `kill` arm, read by the
        /// tests that pin the stop-really-kills contract.
        killed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl BlockingProcess {
        /// The child reads from a duplex reader half the constructor
        /// mints; the returned writer half stays with the test — writing
        /// to it feeds the run's stdout stream, dropping it ends it.
        fn with_stdout() -> (Arc<Self>, tokio::io::DuplexStream) {
            let (writer, reader) = tokio::io::duplex(64);
            (
                Arc::new(Self {
                    stdout: StdMutex::new(Some(Box::new(reader))),
                    exit: Arc::new(StdMutex::new(None)),
                    gate: Arc::new(tokio::sync::Notify::new()),
                    killed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                }),
                writer,
            )
        }

        /// Resolve the child's exit code (the fake process finishes).
        fn finish(&self, exit_code: i32) {
            *self.exit.lock().unwrap_or_else(|e| e.into_inner()) = Some(exit_code);
            self.gate.notify_one();
        }

        /// Whether the child's kill arm fired.
        fn killed(&self) -> bool {
            self.killed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl mirri_os::DynOsProcess for BlockingProcess {
        fn exec<'a>(
            &'a self,
            _cmd: &'a str,
            _args: &'a [&'a str],
            _opts: &'a ExecOptions,
        ) -> mirri_os::DynProcessFuture<'a, anyhow::Result<Box<dyn mirri_os::DynChildProcess>>>
        {
            let stdout = self.stdout.lock().unwrap_or_else(|e| e.into_inner()).take();
            let child: Box<dyn mirri_os::DynChildProcess> = Box::new(BlockingChild {
                stdout,
                stderr: None,
                exit: Arc::clone(&self.exit),
                gate: Arc::clone(&self.gate),
                killed: Arc::clone(&self.killed),
            });
            Box::pin(async move { Ok(child) })
        }
    }

    /// Given a foreground Bash run, when it settles naturally, then the task
    /// row lands Completed{exit_code} with the output appended, and the
    /// ToolResult text is the plain-text captured output (TS parity:
    /// `foregroundCompletionResult`).
    #[tokio::test]
    async fn should_settle_the_foreground_task_when_the_command_completes() {
        let (result, tasks) = run_tracked(
            local_process(),
            "echo done",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        assert_eq!(output_text(&result), "done\n");

        let task = tasks.list().into_iter().next().expect("one task row");
        assert_eq!(task.status, TaskStatus::Completed { exit_code: 0 });
        assert!(
            !task.detached,
            "a natural foreground settle stays foreground"
        );
        assert_eq!(task.output, "done\n", "the output lands on the task row");
    }

    /// Given a foreground Bash run under a detach, when the release fires,
    /// then the tool returns the moved-to-background result immediately,
    /// the process keeps running, and the task later settles Completed
    /// through settle_background_run.
    #[tokio::test]
    async fn should_return_the_backgrounded_result_and_keep_the_process_running_when_detached() {
        use tokio::io::AsyncWriteExt;

        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let (progress, updates) = record_progress();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 5".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        // Poll until the manager holds the running foreground task.
        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running && !task.detached)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the foreground row registers before the progress write");

        writer.write_all(b"partial\n").await.unwrap();
        // Wait until the run consumed the chunk (the progress stream is the
        // observable face) — only then is it safely part of the foreground
        // window the detach result reports.
        let saw_partial = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                updates
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|update| update.text.as_deref() == Some("partial\n"))
                    .then_some(())
            },
        )
        .await;
        assert!(
            saw_partial.is_ok(),
            "the progress stream carries the partial chunk"
        );
        tasks
            .detach_foreground_by_tool_call("toolu-1")
            .expect("the tool call id addresses the foreground task");
        let result = run.await.unwrap();

        let text = output_text(&result);
        assert!(!result.is_error, "{text}");
        assert!(text.contains(&format!("task_id: {task_id}")), "{text}");
        assert!(text.contains("next_step:"), "{text}");
        assert!(text.contains("foreground_output:"), "{text}");
        assert!(text.contains("partial\n"), "{text}");

        // The task row is Running right after the detach (the process keeps
        // running) and detached=true (the background conversion happened).
        let task = tasks.get(&task_id).expect("task is live");
        assert_eq!(task.status, TaskStatus::Running);
        assert!(task.detached);

        // After the fake process exits 0 the task settles Completed with
        // the foreground output carried over.
        process.finish(0);
        drop(writer);
        assert_eq!(
            tasks.wait_for_completion(&task_id, 5).await,
            WaitResult::Completed
        );
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Completed { exit_code: 0 }
        );
        assert!(
            tasks
                .output(&task_id)
                .unwrap()
                .full_output
                .contains("partial\n"),
            "the foreground output rides the task row, was: {}",
            tasks.output(&task_id).unwrap().full_output
        );
    }

    /// Given a foreground Bash run cancelled by the turn, when the cancel
    /// token fires, then the child is killed AND the task settles (never a
    /// dangling Running row).
    #[tokio::test]
    async fn should_settle_the_task_when_the_turn_cancels_the_foreground_run() {
        // The held-open stdout keeps the select loop in the run phase (an
        // immediate stream EOF would let the natural-exit arm claim the
        // child before the cancellation ever fires).
        let (process, writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let cancel = CancelToken::new();
        let cancel_handle = cancel.clone();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel,
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the running foreground row registers before the dispatch");
        cancel_handle.cancel();
        let result = run.await.unwrap();
        drop(writer);

        let text = output_text(&result);
        assert!(text.contains("command cancelled"), "got: {text}");
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the cancelled run must not leave a dangling Running row"
        );
    }

    /// Given a foreground Bash run stopped through the task face (an
    /// external `task.cancel` / session close settles the row mid-run),
    /// when the Terminal release fires while the run is still looping,
    /// then the child is killed and the run answers the cancelled
    /// spelling — the row keeps its first-terminal status.
    #[tokio::test]
    async fn should_kill_and_answer_cancelled_when_an_external_stop_ends_the_foreground_run() {
        // The held-open stdout keeps the select loop in the run phase (see
        // the cancellation test).
        let (process, writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the running foreground row registers before the dispatch");
        // The same transition the task.cancel dispatch performs.
        tasks.stop(&task_id);
        let result = run.await.unwrap();
        drop(writer);

        let text = output_text(&result);
        assert!(text.contains("command cancelled"), "got: {text}");
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the row keeps its first-terminal status"
        );
        assert!(
            process.killed(),
            "the external stop must kill the child, not only flip the row"
        );
    }

    /// Given a foreground Bash run that has already streamed partial output,
    /// when the turn's cancel token fires, then the accumulated output is
    /// preserved on the task row (BH9) — the post-cancel TaskOutput snapshot
    /// reads what the command printed before the cut, not an empty log.
    #[tokio::test]
    async fn should_preserve_accumulated_output_when_the_turn_cancels_the_foreground_run() {
        use tokio::io::AsyncWriteExt;

        // The held-open stdout keeps the select loop in the run phase (see
        // the settle-on-cancel test).
        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let cancel = CancelToken::new();
        let cancel_handle = cancel.clone();
        let (progress, updates) = record_progress();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel,
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the running foreground row registers before the dispatch");

        // Write a partial chunk and confirm the run consumed it (the progress
        // stream is the observable face) — only then is it safely part of the
        // foreground window the cancel is about to cut short. Cancelling a
        // run that wrote nothing produces an always-empty row, which cannot
        // distinguish red from green.
        writer.write_all(b"partial\n").await.unwrap();
        let saw_partial = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                updates
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|update| update.text.as_deref() == Some("partial\n"))
                    .then_some(())
            },
        )
        .await;
        assert!(
            saw_partial.is_ok(),
            "the progress stream carries the partial chunk"
        );
        cancel_handle.cancel();
        let result = run.await.unwrap();
        drop(writer);

        let text = output_text(&result);
        assert!(text.contains("command cancelled"), "got: {text}");
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the cancelled run must not leave a dangling Running row"
        );
        assert!(
            tasks
                .output(&task_id)
                .unwrap()
                .full_output
                .contains("partial\n"),
            "the pre-cancel output must ride the task row (BH9), was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );
    }

    /// Given a foreground Bash run that has already streamed partial output,
    /// when an external stop (`task.cancel` / session close, the Terminal
    /// release) settles the row mid-run, then the accumulated output is
    /// preserved on the task row (BH9) — the same append-before-settle order
    /// as the natural-completion path.
    #[tokio::test]
    async fn should_preserve_accumulated_output_when_an_external_stop_ends_the_foreground_run() {
        use tokio::io::AsyncWriteExt;

        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let (progress, updates) = record_progress();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the running foreground row registers before the dispatch");

        // The partial chunk must be consumed by the run before the external
        // stop cuts it short (an unconsumed write cannot distinguish red from
        // green — the row would be empty either way).
        writer.write_all(b"partial\n").await.unwrap();
        let saw_partial = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                updates
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|update| update.text.as_deref() == Some("partial\n"))
                    .then_some(())
            },
        )
        .await;
        assert!(
            saw_partial.is_ok(),
            "the progress stream carries the partial chunk"
        );
        // The same transition the task.cancel dispatch performs.
        tasks.stop(&task_id);
        let result = run.await.unwrap();
        drop(writer);

        let text = output_text(&result);
        assert!(text.contains("command cancelled"), "got: {text}");
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the row keeps its first-terminal status"
        );
        assert!(
            process.killed(),
            "the external stop must kill the child, not only flip the row"
        );
        assert!(
            tasks
                .output(&task_id)
                .unwrap()
                .full_output
                .contains("partial\n"),
            "the pre-stop output must ride the task row (BH9), was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );
    }

    /// Given a foreground Bash run under a persisting task manager that has
    /// already streamed partial output, when the turn cancels, then the
    /// preserved output is already on disk (`output.log`) — a resumed
    /// session keeps the pre-cancel history (BH9's durability face).
    #[tokio::test]
    async fn should_persist_the_preserved_output_when_the_turn_cancels_the_foreground_run() {
        use tokio::io::AsyncWriteExt;

        let tmp = tempfile::tempdir().unwrap();
        let persistence = Arc::new(crate::task_persist::TaskPersistence::new(
            tmp.path().join("tasks"),
            Arc::new(mirri_os::LocalSyncFs::new()),
        ));
        let tasks = Arc::new(TaskManager::with_persistence(Arc::clone(&persistence)));
        let cancel = CancelToken::new();
        let cancel_handle = cancel.clone();
        let (progress, updates) = record_progress();
        let (process, mut writer) = BlockingProcess::with_stdout();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel,
            progress,
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the running foreground row registers before the dispatch");

        // The partial chunk must be consumed by the run before the cancel.
        writer.write_all(b"partial\n").await.unwrap();
        let saw_partial = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                updates
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|update| update.text.as_deref() == Some("partial\n"))
                    .then_some(())
            },
        )
        .await;
        assert!(
            saw_partial.is_ok(),
            "the progress stream carries the partial chunk"
        );
        cancel_handle.cancel();
        let result = run.await.unwrap();
        drop(writer);

        assert!(
            output_text(&result).contains("command cancelled"),
            "got: {}",
            output_text(&result)
        );
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the cancelled run settles Stopped under persistence too"
        );
        let on_disk = persistence.read_output(&task_id, 0, 1024).unwrap();
        assert!(
            on_disk.contains("partial\n"),
            "the pre-cancel output must already be on disk, was: {on_disk:?}"
        );
    }

    /// Given a directly backgrounded command that has already streamed
    /// output, when the task is stopped (task.cancel on a running background
    /// row), then the row's output carries the synthetic cancel reason
    /// exactly once — the chunks already landed per-append (BH4) and the
    /// runner lands the cut-short reason itself (the
    /// ExternalEndState::Cancelled arm), so the settlement must not
    /// re-land it.
    #[tokio::test]
    async fn should_land_the_synthetic_cancel_reason_once_when_a_background_task_is_stopped() {
        use tokio::io::AsyncWriteExt;

        // Given a directly backgrounded run whose stdout the test feeds.
        let (process, mut writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let result = start_background_command(StartBackgroundCommandInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "long build".to_string(),
            cwd: None,
            timeout_secs: None,
            lifetime_exempt: false,
            description: "cancel a background run".to_string(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            dispatcher: "agent-main".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;

        assert!(!result.is_error);
        let task_id = extract_task_id(&output_text(&result));

        // And the streamed chunk has landed on the running row.
        writer.write_all(b"streamed\n").await.unwrap();
        let landed = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .output(&task_id)
                    .filter(|output| output.full_output.contains("streamed\n"))
                    .map(|_| ())
            },
        )
        .await;
        assert!(
            landed.is_ok(),
            "the streamed chunk must land before the stop, was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );

        // …then the row settles Stopped and the synthetic cancel reason
        // lands (the runner appends it asynchronously after the signal
        // fires, so poll for it rather than racing the append).
        tasks.stop(&task_id);
        let settled = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                (tasks.get(&task_id).unwrap().status == TaskStatus::Stopped
                    && tasks
                        .output(&task_id)
                        .is_some_and(|output| output.full_output.contains("command cancelled")))
                .then_some(())
            },
        )
        .await;
        drop(writer);
        assert!(
            settled.is_ok(),
            "the stopped background run must settle Stopped with the synthetic reason, was: {:?}",
            tasks.output(&task_id).map(|output| output.full_output)
        );

        // …and the output carries the stream plus the synthetic cancel
        // reason exactly once.
        let output = tasks.output(&task_id).unwrap().full_output;
        assert!(
            output.contains("streamed\n"),
            "the streamed output rides the row, was: {output:?}"
        );
        let reason_count = output.matches("command cancelled").count();
        assert_eq!(
            reason_count, 1,
            "the synthetic cancel reason lands exactly once, was: {output:?}"
        );
    }

    /// Given a foreground command the user detaches mid-run, when the run
    /// hands over to the background continuation, then the converted task's
    /// archive keeps the fingerprint the foreground capture attached (US14.1:
    /// the detach conversion must not lose the identity). Runs against the
    /// real local process provider so the fingerprint is a real one.
    #[tokio::test]
    async fn should_keep_the_fingerprint_when_the_user_detaches_a_foreground_run() {
        let tasks = Arc::new(TaskManager::new());
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: local_process(),
            command: "sleep 30".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-detach".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        // Wait for the foreground row, then fire the user detach (the same
        // transition the task.detach dispatch performs).
        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running && !task.detached)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the foreground row registers before the detach");
        tasks
            .detach_foreground_by_tool_call("toolu-detach")
            .expect("the tool call id addresses the foreground task");
        let result = run.await.unwrap();
        assert!(!result.is_error, "{}", output_text(&result));

        // The converted archive carries the fingerprint (a real child was
        // alive at capture time), and the detach did not lose it.
        let task = tasks.get(&task_id).expect("task registered");
        assert!(task.detached, "the detached run is a background task");
        let fingerprint = task
            .fingerprint
            .as_ref()
            .expect("the converted archive carries the fingerprint (US14.1)");
        assert!(fingerprint.pid > 0);
        #[cfg(unix)]
        assert_eq!(fingerprint.pgid, fingerprint.pid);

        // Cleanup: stop the still-running backgrounded task.
        tasks.stop(&task_id);
    }

    /// Given a process double that claims a process group but has no real OS
    /// process behind it, when the fingerprint capture runs, then no
    /// fingerprint is recorded — a probe that cannot confirm a live process
    /// must never attach an identity (ADR-012: recording semantics, the
    /// not-alive branch).
    #[tokio::test]
    async fn should_record_no_fingerprint_when_the_probe_cannot_confirm_the_child() {
        let tasks = Arc::new(TaskManager::new());
        let reg = tasks.register_foreground(
            TaskKind::Process {
                command: Some("fake".to_string()),
                dispatcher: None,
            },
            "fake child".to_string(),
            "session-1".to_string(),
            Some("toolu-fake".to_string()),
        );
        // A double with a claimed group but pid 0 — probe_process's
        // non-positive-pid sentinel answers not-alive.
        struct GroupClaimingDouble;
        impl mirri_os::DynChildProcess for GroupClaimingDouble {
            fn pgid(&self) -> Option<i32> {
                Some(0)
            }
            fn wait(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<i32>> {
                Box::pin(async { Ok(0) })
            }
            fn kill(&mut self) -> mirri_os::DynProcessFuture<'_, anyhow::Result<()>> {
                Box::pin(async { Ok(()) })
            }
        }
        capture_fingerprint(&GroupClaimingDouble, &tasks, &reg.task_id);
        assert!(
            tasks.get(&reg.task_id).unwrap().fingerprint.is_none(),
            "a probe that cannot confirm a live child must record nothing"
        );
    }

    /// Given a detached Bash run, when the task is stopped afterwards (the
    /// overview's Stop path — task.cancel on a running background row),
    /// then the OS process is REALLY killed (D-63), not only the row
    /// flipped.
    #[tokio::test]
    async fn should_kill_the_process_when_a_detached_task_is_stopped() {
        let (process, writer) = BlockingProcess::with_stdout();
        let tasks = Arc::new(TaskManager::new());
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "sleep 300".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-1".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));

        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running && !task.detached)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the foreground row registers before the detach");
        tasks
            .detach_foreground_by_tool_call("toolu-1")
            .expect("the tool call id addresses the foreground task");
        let result = run.await.unwrap();
        assert!(output_text(&result).contains("next_step: The task now runs in the background"));

        // When the detached task is stopped, the process dies too.
        tasks.stop(&task_id);
        mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(2),
            Duration::from_millis(10),
            || process.killed().then_some(()),
        )
        .await
        .expect("the detached continuation must kill the child on stop");
        assert_eq!(
            tasks.get(&task_id).unwrap().status,
            TaskStatus::Stopped,
            "the stopped row settles Stopped"
        );
        drop(writer);
    }

    #[test]
    fn should_allow_a_diagnostic_snapshot_when_the_task_was_moved_to_background() {
        let text = moved_to_background_output("task-1", "d", None, "");
        assert!(text.contains("single non-blocking"), "{text}");
        assert!(text.contains("only completion"), "{text}");
        let started = background_started_output("task-1", "d");
        assert!(started.contains("single non-blocking"), "{started}");
    }

    #[test]
    fn should_still_forbid_blocking_wait_in_that_copy() {
        let text = moved_to_background_output("task-1", "d", None, "");
        assert!(text.contains("never wait on it with block=true"), "{text}");
        let started = background_started_output("task-1", "d");
        assert!(
            started.contains("never wait on it with block=true"),
            "{started}"
        );
    }

    #[test]
    fn should_guide_away_from_prefixing_cd_in_the_tool_description() {
        let (_tasks, tool) = test_tool();
        let description = tool.description();
        assert!(
            description
                .contains("pass the 'cwd' parameter instead of prefixing the command with `cd`")
        );
    }

    #[test]
    fn should_pass_output_through_untouched_when_within_the_view_budget() {
        // Given 100 bytes of output
        let small = "x".repeat(100);

        // When the bounded view is built
        let view = bounded_view(&small);

        // Then the text is byte-identical and nothing is elided
        assert_eq!(view.text, small);
        assert_eq!(view.elided_bytes, 0);
        assert!(view.head.is_empty());
        assert!(view.tail.is_empty());
        assert_eq!(view.total_bytes, small.len());
    }

    #[test]
    fn should_keep_head_and_tail_halves_with_an_elision_notice_when_over_budget() {
        // Given a line-numbered stream well over the 16 KiB budget
        let line = |i: usize| format!("line-{i:06}\n");
        let total: String = (0..3000).map(line).collect::<Vec<_>>().join("");

        // When the bounded view is built
        let view = bounded_view(&total);

        // Then both windows are present, the middle is elided, and the notice
        // names the total byte count
        assert!(view.text.starts_with("line-000000\n"));
        assert!(view.text.contains("line-002999\n"));
        assert!(view.elided_bytes > 0);
        assert!(view.text.contains(&format!(
            "[Output elided: kept first 8 KiB + last 8 KiB of {} bytes",
            total.len()
        )));
        assert!(view.total_bytes == total.len());

        // And the head window does not run into the tail window (elision really
        // happened — the two windows are disjoint)
        let head_end = view.text.find("line-000008\n").unwrap();
        let tail_start = view.text.rfind("line-002999\n").unwrap();
        assert!(head_end < tail_start);
    }

    #[test]
    fn should_align_windows_to_line_boundaries_when_the_output_has_lines() {
        // Given a line-numbered stream over the budget with no line longer
        // than the head window — alignment has room to succeed
        let line = |i: usize| format!("line-{i:06}\n");
        let total: String = (0..3000).map(line).collect::<Vec<_>>().join("");

        // When the bounded view is built
        let view = bounded_view(&total);

        // Then the head window ends on a line boundary and the tail window
        // starts on one — the elided region is whole lines, never a fragment
        assert!(
            view.head.ends_with('\n'),
            "head must end at a line boundary"
        );
        assert!(
            view.tail.starts_with("line-"),
            "tail must start at a line start, got {:?}",
            &view.tail[..view.tail.len().min(16)]
        );
        assert!(view.head.len() <= FOREGROUND_VIEW_BUDGET);
        assert!(view.tail.len() <= FOREGROUND_VIEW_BUDGET);

        // And the elided span is a whole number of lines of the stream
        assert_eq!(view.elided_bytes % 12, 0);
        assert_eq!(
            view.head.len() + view.elided_bytes + view.tail.len(),
            total.len()
        );
    }

    #[test]
    fn should_degrade_to_a_byte_aligned_cut_when_there_is_no_newline_to_align_to() {
        // Given a single line longer than the whole budget (no newline to align
        // to — the byte-aligned degradation)
        let one_long_line = "y".repeat(40 * 1024);

        // When the bounded view is built
        let view = bounded_view(&one_long_line);

        // Then the view still fits the budget with the notice (byte-aligned
        // degradation does not block, and the text stays valid UTF-8 by
        // construction)
        assert!(view.text.len() < one_long_line.len());
        assert!(view.head.len() <= FOREGROUND_VIEW_BUDGET);
        assert!(view.tail.len() <= FOREGROUND_VIEW_BUDGET);
        assert!(one_long_line.starts_with(&view.head));
        assert!(one_long_line.ends_with(&view.tail));
    }

    #[test]
    fn should_keep_the_whole_tail_window_when_its_only_newline_closes_the_cut_range() {
        // Saturate with an over-budget run, then put the only newline at the
        // very end of the window the tail would take.
        let mut total = "z".repeat(2 * FOREGROUND_VIEW_BUDGET + 8 * 1024);
        total.push('\n');
        total.push_str(&"w".repeat(8 * 1024 - 1));

        // When the bounded view is built
        let view = bounded_view(&total);

        // Then the tail window keeps its byte-aligned cut (the same
        // best-effort degradation the head window applies) and the summaries
        // stay consistent: both windows are non-empty and the elided span is
        // exactly what the notice claims
        assert!(view.elided_bytes > 0);
        assert!(
            !view.tail.is_empty(),
            "the tail window must never empty out"
        );
        assert!(total.ends_with(&view.tail));
        assert_eq!(
            view.head.len() + view.elided_bytes + view.tail.len(),
            total.len()
        );
        assert_eq!(view.total_bytes, total.len());
    }

    #[test]
    fn should_keep_multibyte_utf8_intact_across_the_cut_points() {
        // Given over-budget output of multibyte characters (no ASCII anywhere)
        let total = "失败详情".repeat(6000);

        // When the bounded view is built
        let view = bounded_view(&total);

        // Then the cut points never split a character — each window is a whole
        // number of the 3-byte characters and is an exact prefix / suffix of
        // the input, no replacement characters appear, and the view is shorter
        // than the input
        assert!(view.elided_bytes > 0);
        assert!(!view.text.contains('\u{FFFD}'));
        assert_eq!(view.head.len() % 3, 0, "head must end on a char boundary");
        assert_eq!(view.tail.len() % 3, 0, "tail must start on a char boundary");
        assert!(total.starts_with(&view.head));
        assert!(total.ends_with(&view.tail));
        assert!(view.text.len() < total.len());
    }

    #[test]
    fn should_fold_the_handle_into_the_elision_notice_when_composing_the_view() {
        // Given an over-budget capture whose retrieval handle is known
        let total = "line-".repeat(10_000);
        let view = bounded_view(&total);

        // When the text is composed with the handle
        let text = view.with_handle(Some("task-7"));

        // Then the handle sits inside the notice's own brackets, so omission
        // and the way back are disclosed together — and the windows survive
        assert!(text.contains(&format!(
            "[Output elided: kept first 8 KiB + last 8 KiB of {} bytes; \
             saved output: task-7]",
            total.len()
        )));
        assert!(text.contains("[Output elided"));
        assert!(
            !text.contains("bytes]\n"),
            "the notice must carry the handle"
        );
    }

    #[test]
    fn should_still_compose_the_windows_when_composing_an_over_budget_view_without_a_handle() {
        // Given an over-budget capture and NO retrieval handle (no persistence
        // layer, or the append failed)
        let total = "line-".repeat(10_000);
        let view = bounded_view(&total);
        let view_text = view.text.clone();

        // When the text is composed without a handle
        let text = view.with_handle(None);

        // Then the omission is still disclosed — and disclosed alone: no
        // dangling `saved output:` clause promising a read-back that does not
        // exist, and the notice closes on its own bracket
        assert!(
            text.contains(&format!(
                "[Output elided: kept first 8 KiB + last 8 KiB of {} bytes]\n",
                total.len()
            )),
            "got: {}",
            &text[..text.len().min(400)]
        );
        assert!(!text.contains("saved output"), "no handle may be promised");
        assert_eq!(
            text, view_text,
            "without a handle the composition is the view's own text"
        );
    }

    #[test]
    fn should_return_the_text_unchanged_when_composing_a_within_budget_view_with_a_handle() {
        // Given output that fits the budget (nothing was elided)
        let small = "ok\n";
        let view = bounded_view(small);

        // When the text is composed with a handle
        let text = view.with_handle(Some("task-7"));

        // Then the output is untouched: there is no omission to pair, so the
        // handle line stays the caller's business
        assert_eq!(text, small);
        assert!(!text.contains("Output elided"));
        assert!(!text.contains("saved output"));
    }

    // -------------------------------------------------------------------------
    // US-OC1: the retrieval handle line in a settled foreground result
    // -------------------------------------------------------------------------

    fn persisted(path: &str, bytes: u64) -> AppendOutcome {
        AppendOutcome {
            persisted_bytes: bytes,
            log_path: Some(PathBuf::from(path)),
        }
    }

    #[test]
    fn should_append_the_retrieval_handle_after_the_status_line_on_a_failed_command() {
        // Given a natural-completion result with a handle
        let handle = output_handle_line("task-1", &persisted("/tmp/tasks/task-1/output.log", 128));
        let result = format_external_result(1, "out\nerr\n".to_string(), Some(&handle));

        // Then the text runs body -> status line -> handle line, in that order
        let text = output_text(&result);
        let body_end = text.find("Command failed with exit code: 1.").unwrap();
        let handle_at = text.find("Output saved: 128 bytes.").unwrap();
        assert!(body_end < handle_at, "got: {text}");
        assert!(text.contains("TaskOutput id: task-1"), "got: {text}");
        assert!(
            text.ends_with("(log: /tmp/tasks/task-1/output.log)."),
            "got: {text}"
        );
    }

    #[test]
    fn should_not_append_a_handle_when_the_append_did_not_land_on_disk() {
        // Given a natural-completion result with no handle (append failed or
        // no persistence)
        let result = format_external_result(0, "ok\n".to_string(), None);

        // Then the text carries no retention claim
        let text = output_text(&result);
        assert!(!text.contains("Output saved:"), "got: {text}");
        assert_eq!(text, "ok\n");
    }

    #[test]
    fn should_not_append_a_handle_for_empty_output() {
        // Given a successful command that printed nothing
        let result = format_external_result(0, String::new(), Some("never"));

        // Then the placeholder text carries no handle
        let text = output_text(&result);
        assert_eq!(text, "Command executed successfully.");
    }

    #[test]
    fn should_not_append_a_handle_after_the_failure_placeholder_when_output_is_empty() {
        // Given a failing command that printed nothing but whose (empty)
        // append still produced an outcome
        let handle = output_handle_line("task-3", &persisted("/tmp/tasks/task-3/output.log", 0));
        let result = format_external_result(2, String::new(), Some(&handle));

        // Then the placeholders stand alone — nothing was captured, so there
        // is nothing to retrieve
        assert_eq!(
            output_text(&result),
            "Process exited with code 2\nCommand failed with exit code: 2."
        );
    }

    #[test]
    fn should_keep_the_view_the_status_line_and_the_handle_ordered_on_an_over_budget_failure() {
        // Given over-budget output failing with exit 1 (the US-OC2 5th
        // acceptance + US-OC1 line-order combined scenario)
        let line = |i: usize| format!("row-{i:06}\n");
        let total: String = (0..3000).map(line).collect::<Vec<_>>().join("");
        let handle = output_handle_line(
            "task-2",
            &persisted("/tmp/tasks/task-2/output.log", total.len() as u64),
        );

        // When the settled result is composed (view first, then the formatter)
        let view = bounded_view(&total);
        let result = format_external_result(1, view.text.clone(), Some(&handle));
        let text = output_text(&result);

        // Then the head window, the elision notice, the tail window, the
        // status line, and the handle line are all present, in that order —
        // the elision did not swallow the failure signal
        let head_at = text.find("row-000000").unwrap();
        let notice_at = text.find("[Output elided").unwrap();
        let tail_at = text.rfind("row-002999").unwrap();
        let status_at = text.find("Command failed with exit code: 1.").unwrap();
        let handle_at = text.find("Output saved:").unwrap();
        assert!(
            head_at < notice_at
                && notice_at < tail_at
                && tail_at < status_at
                && status_at < handle_at,
            "got: {text}"
        );
    }

    #[test]
    fn should_keep_the_view_the_status_line_and_the_handle_ordered_on_an_over_budget_success() {
        // Given over-budget output succeeding (exit 0 takes no status line —
        // the handle follows the view directly)
        let total = "line-".repeat(6_000);
        let handle = output_handle_line(
            "task-9",
            &persisted("/tmp/tasks/task-9/output.log", total.len() as u64),
        );

        // When the settled result is composed
        let view = bounded_view(&total);
        let result = format_external_result(0, view.text.clone(), Some(&handle));
        let text = output_text(&result);

        // Then the notice, then the (last) tail fragment, then the handle —
        // and no success placeholder was appended
        let notice_at = text.find("[Output elided").unwrap();
        let handle_at = text.find("Output saved:").unwrap();
        assert!(notice_at < handle_at, "got: {text}");
        assert!(
            !text.contains("Command executed successfully."),
            "got: {text}"
        );
    }

    #[test]
    fn should_fold_the_handle_into_the_elision_notice_and_keep_the_handle_line() {
        // Given an over-budget capture with a known persistence outcome
        let total = "line-".repeat(6_000);

        // When the disclosed body is composed (view + notice handle) and then
        // formatted with the handle line
        let body = bounded_view(&total).with_handle(Some("task-5"));
        let handle =
            output_handle_line("task-5", &persisted("/tmp/tasks/task-5/output.log", 90_000));
        let result = format_external_result(1, body, Some(&handle));
        let text = output_text(&result);

        // Then the omission names the way back in its own brackets, and the
        // full retrieval line closes the result
        assert!(text.contains("; saved output: task-5]"), "got: {text}");
        let status_at = text.find("Command failed with exit code: 1.").unwrap();
        let handle_at = text.find("Output saved: 90000 bytes.").unwrap();
        assert!(status_at < handle_at, "got: {text}");
    }

    #[test]
    fn should_name_an_unavailable_log_path_when_the_outcome_carries_none() {
        // Given an append that landed but reported no log path
        let outcome = AppendOutcome {
            persisted_bytes: 7,
            log_path: None,
        };

        // Then the handle still names the bytes and the way back
        assert_eq!(
            output_handle_line("task-4", &outcome),
            "Output saved: 7 bytes. Retrieve with TaskOutput id: task-4 (log: <unavailable>)."
        );
    }

    /// A managed tempdir standing in for the session directory whose `tasks/`
    /// subdirectory backs a [`TaskPersistence`].
    fn persisted_tasks() -> (Arc<TaskManager>, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let persistence = Arc::new(crate::task_persist::TaskPersistence::new(
            tmp.path().join("tasks"),
            Arc::new(mirri_os::LocalSyncFs::new()),
        ));
        (Arc::new(TaskManager::with_persistence(persistence)), tmp)
    }

    #[tokio::test]
    async fn should_close_a_natural_completion_with_the_retrieval_handle_when_output_persists() {
        // Given a manager whose task output is mirrored to disk
        let (tasks, _tmp) = persisted_tasks();

        // When a foreground command prints and settles naturally
        let result = run_foreground_tracked(RunForegroundTrackedInputs {
            process: local_process(),
            command: "printf 'done\\n'".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(30),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-handle".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;

        // Then the body is untouched and the retrieval handle closes the text,
        // naming the row and the on-disk log the model can read back
        let text = output_text(&result);
        let task_id = tasks
            .list()
            .into_iter()
            .map(|task| task.id)
            .find(|id| text.contains(id.as_str()))
            .expect("the handle names the registered task id");
        assert_eq!(
            text,
            format!(
                "done\nOutput saved: 5 bytes. Retrieve with TaskOutput id: {task_id} \
                 (log: {}).",
                _tmp.path()
                    .join("tasks")
                    .join(&task_id)
                    .join("output.log")
                    .display()
            )
        );
    }

    #[tokio::test]
    async fn should_append_no_handle_when_no_persistence_layer_retains_the_output() {
        // Given a manager without persistence
        // When a foreground command prints and settles naturally
        let (result, _tasks) = run_tracked(
            local_process(),
            "printf 'plain\\n'",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        // Then there is no retention claim to make
        assert_eq!(output_text(&result), "plain\n");
        assert!(!output_text(&result).contains("Output saved:"));
    }

    #[tokio::test]
    async fn should_bound_the_settled_result_when_output_is_over_budget() {
        // Given a manager whose task output is mirrored to disk
        let (tasks, _tmp) = persisted_tasks();

        // When a foreground command prints well over the view budget
        let result = run_foreground_tracked(RunForegroundTrackedInputs {
            process: local_process(),
            command: "seq 1 5000".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(30),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress: ToolProgressHandle::default(),
            tasks: Arc::clone(&tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-bounded".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        })
        .await;

        // Then the model sees the head, the elision notice naming the way
        // back, the tail, and the retrieval handle — not the 5000 lines
        let text = output_text(&result);
        assert!(text.starts_with("1\n"), "got head: {}", &text[..200]);
        assert!(
            text.contains("[Output elided: kept first 8 KiB + last 8 KiB of"),
            "the view discloses its elision"
        );
        assert!(
            text.contains("; saved output: Output saved:"),
            "the notice names the way back"
        );
        assert!(
            text.contains("\n5000\nOutput saved:"),
            "got tail: {}",
            &text[text.len() - 300..]
        );
        assert!(
            text.len() < 20 * 1024,
            "the view plus the handle must stay near the budget"
        );
    }

    #[tokio::test]
    async fn should_disclose_the_omission_alone_when_the_over_budget_output_was_not_retained() {
        // Given a manager WITHOUT persistence (nothing lands on disk)
        // When a foreground command prints well over the view budget
        let (result, _tasks) = run_tracked(
            local_process(),
            "seq 1 5000",
            Some(30),
            CancelToken::new(),
            ToolProgressHandle::default(),
        )
        .await;

        // Then the view still bounds and discloses the omission — without a
        // `saved output:` clause, since there is no read-back to point at
        let text = output_text(&result);
        assert!(text.starts_with("1\n"), "got head: {}", &text[..200]);
        assert!(
            text.contains("[Output elided: kept first 8 KiB + last 8 KiB of "),
            "the view discloses its elision"
        );
        assert!(
            !text.contains("saved output"),
            "no retention may be claimed; got: {}",
            &text[..400]
        );
        assert!(!text.contains("Output saved:"), "no handle line either");
        assert!(
            text.ends_with("5000\n"),
            "got tail: {}",
            &text[text.len() - 100..]
        );
    }

    /// Run a foreground command under `sh -c`, feed `output` through a
    /// blocking process double, wait until the run consumed every byte, then
    /// detach the run through its tool call id. Returns the settled tool
    /// result, the emitted output, and the row's task id.
    async fn emit_then_detach(
        tasks: &Arc<TaskManager>,
        output: &str,
    ) -> (ToolResult, String, String) {
        use tokio::io::AsyncWriteExt;

        let (process, mut writer) = BlockingProcess::with_stdout();
        let (progress, updates) = record_progress();
        let run = tokio::spawn(run_foreground_tracked(RunForegroundTrackedInputs {
            process: Arc::clone(&process) as Arc<dyn DynOsProcess>,
            command: "big build".to_string(),
            cwd: None,
            foreground_timeout_secs: Some(60),
            background_rearm_secs: Some(600),
            lifetime_exempt: false,
            cancel: CancelToken::new(),
            progress,
            tasks: Arc::clone(tasks),
            session_id: "session-1".to_string(),
            agent_id: "agent-main".to_string(),
            tool_call_id: "toolu-bounded-detach".to_string(),
            env_allowlist: Vec::new(),
            fence: None,
        }));
        let task_id = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                tasks
                    .list()
                    .into_iter()
                    .find(|task| task.status == TaskStatus::Running && !task.detached)
                    .map(|task| task.id)
            },
        )
        .await
        .expect("the foreground row registers before the write");

        writer.write_all(output.as_bytes()).await.unwrap();
        let expected = output.len();
        let consumed = mirri_test_support::wait_for::wait_for_async(
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                let seen: usize = updates
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|update| update.text.as_deref().map_or(0, str::len))
                    .sum();
                (seen >= expected).then_some(())
            },
        )
        .await;
        assert!(
            consumed.is_ok(),
            "the run must consume the output before the detach"
        );

        tasks
            .detach_foreground_by_tool_call("toolu-bounded-detach")
            .expect("the tool call id addresses the foreground task");
        let result = run.await.unwrap();
        (result, output.to_string(), task_id)
    }

    #[tokio::test]
    async fn should_compose_a_bounded_view_naming_the_running_row_in_a_detach_result() {
        // Given a foreground run whose output is over the view budget and a
        // manager whose task output is mirrored to disk
        let (tasks, _tmp) = persisted_tasks();
        let emitted = "b".repeat(40 * 1024);
        let (result, body, task_id) = emit_then_detach(&tasks, &emitted).await;

        // Then the foreground window drops its middle to the budget and the
        // notice names the retrieval face that exists now — the still-running
        // row, which is what TaskOutput reads
        let text = output_text(&result);
        let (metadata, foreground) = text
            .split_once("\n\nforeground_output:\n")
            .unwrap_or_else(|| panic!("the metadata block precedes the window, got: {text}"));
        assert!(
            metadata.starts_with(&format!("task_id: {task_id}\n"))
                && metadata.contains("status: running")
                && metadata.contains("next_step:"),
            "the metadata block leads and names the running row, got: {metadata}"
        );
        assert!(
            foreground.contains(&format!(
                "[Output elided: kept first 8 KiB + last 8 KiB of {} bytes; \
                 saved output: task {task_id}]",
                body.len()
            )),
            "got: {}",
            &foreground[..foreground.len().min(400)]
        );
        assert!(
            !foreground.contains("Output saved:"),
            "a still-running run has no settled log size to claim"
        );
        assert!(foreground.contains("bbbb"), "the tail window survives");
        assert!(
            foreground.len() < body.len(),
            "the window must be shorter than the emitted output, got {} of {}",
            foreground.len(),
            body.len()
        );
    }

    /// A within-budget detach result carries the foreground window verbatim:
    /// the view is zero-touch, so no elision notice (and no handle) appears.
    #[tokio::test]
    async fn should_keep_the_moved_to_background_output_untouched_when_it_fits_the_budget() {
        // Given a run emitting a small amount of output before the detach
        let (tasks, _tmp) = persisted_tasks();
        let (result, _body, task_id) = emit_then_detach(&tasks, "partial\n").await;

        // Then the foreground section is exactly what was emitted
        let text = output_text(&result);
        assert!(
            text.ends_with("\n\nforeground_output:\npartial\n"),
            "got tail: {}",
            &text[text.len() - 200..]
        );
        assert!(!text.contains("[Output elided"), "nothing was elided");
        assert!(!text.contains("Output saved:"), "the row has not settled");
        assert!(
            text.contains(&format!("task_id: {task_id}\n")),
            "got: {text}"
        );
    }

    /// P-006 M0: the Bash tool's command-fence policy against the real
    /// macOS sandbox. Every case goes through the registered foreground
    /// path, so the assertions see exactly what the model would see
    /// (`ToolResult::is_error` + the captured output).
    #[cfg(target_os = "macos")]
    mod fence_tests {
        use super::*;
        use crate::permission::{PermissionManager, PermissionMode};
        use crate::tools::WorkspacePaths;

        const FENCE_FLAG: &str = "MIRRI_COMMAND_FENCE";

        /// A BashTool whose fence inputs are live: the permission manager
        /// in `mode` and `workspace` as the session sandbox, under the
        /// default (section-absent) fence configuration — the flag alone
        /// decides.
        fn fenced_bash_tool(mode: PermissionMode, workspace: Arc<WorkspacePaths>) -> BashTool {
            fenced_bash_tool_with(mode, workspace, None)
        }

        /// [`fenced_bash_tool`] with an explicit `[command-fence]` section.
        fn fenced_bash_tool_with(
            mode: PermissionMode,
            workspace: Arc<WorkspacePaths>,
            config: Option<Arc<crate::config::CommandFenceConfig>>,
        ) -> BashTool {
            let permission_manager = Arc::new(PermissionManager::new(mode, vec![]));
            let tasks = Arc::new(TaskManager::new());
            BashTool::new(
                tasks,
                "agent-test".to_string(),
                "session-test".to_string(),
                local_process(),
                Vec::new(),
                Some(workspace.root().to_path_buf()),
            )
            .with_command_fence(permission_manager, workspace, config)
        }

        /// A scratch directory guaranteed OUTSIDE every allow root: under
        /// the crate's own target dir. A `tempfile::tempdir()` would live
        /// inside the OS temp tree, which the fence unconditionally allows
        /// — the write would succeed and the test would prove nothing.
        fn outside_scratch_dir(name: &str) -> PathBuf {
            let dir = std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join("target")
                .join("test-fence-outside-tool")
                .join(format!("{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("create outside scratch dir");
            dir
        }

        /// Run `echo x > target` through a fresh tool over `workspace`.
        async fn write_outside(
            mode: PermissionMode,
            workspace: Arc<WorkspacePaths>,
            target: &std::path::Path,
        ) -> ToolResult {
            let tool = fenced_bash_tool(mode, workspace);
            execute_tool(
                &tool,
                serde_json::json!({ "command": format!("echo x > {target:?}") }),
            )
            .await
        }

        /// Given a yolo-mode session with the fence flag opted in, when the
        /// Bash tool writes outside the workspace root, then the run fails
        /// and the file never appears — the write is denied by the OS, not
        /// by command-text inspection.
        #[tokio::test]
        async fn should_fail_the_outside_write_when_yolo_and_fenced() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("yolo-deny").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));

            // When
            let result = write_outside(PermissionMode::Yolo, workspace, &target).await;

            // Then
            assert!(
                result.is_error,
                "the denied write must surface as a failed run: {result:?}"
            );
            assert!(
                !target.exists(),
                "the outside file must not be created: {}",
                output_text(&result)
            );
        }

        /// Given a yolo session with no fence flag but `[command-fence]
        /// enabled = true`, when the Bash tool writes outside the workspace,
        /// then the run fails — the config section alone switches the fence
        /// on (env unset lets the config decide).
        #[tokio::test]
        async fn should_fail_the_outside_write_when_the_config_section_is_enabled() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("config-on").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let config = Arc::new(crate::config::CommandFenceConfig {
                enabled: true,
                ..crate::config::CommandFenceConfig::default()
            });

            // When
            let tool = fenced_bash_tool_with(PermissionMode::Yolo, workspace, Some(config));
            let result = execute_tool(
                &tool,
                serde_json::json!({ "command": format!("echo x > {target:?}") }),
            )
            .await;

            // Then
            assert!(
                result.is_error,
                "the config section must fence the run: {result:?}"
            );
            assert!(
                !target.exists(),
                "the outside file must not be created: {}",
                output_text(&result)
            );
        }

        /// Given the same fenced yolo session after the outside directory
        /// was granted (the directory-grant pipeline's runtime effect —
        /// `WorkspacePaths::add_additional`), when the command writes there,
        /// then it succeeds: the grant widens the fence.
        #[tokio::test]
        async fn should_succeed_after_the_directory_is_granted_when_fenced() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let outside = outside_scratch_dir("yolo-granted");
            let target = outside.join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            workspace.add_additional(outside.clone());

            // When
            let result = write_outside(PermissionMode::Yolo, workspace, &target).await;

            // Then
            assert!(
                !result.is_error,
                "the granted directory must be writable: {}",
                output_text(&result)
            );
            assert!(target.exists(), "the granted write must land");
            let _ = std::fs::remove_file(&target);
        }

        /// Given an auto-mode session with the fence flag on, when the Bash
        /// tool writes outside the workspace, then the write succeeds —
        /// auto is the user-adjudicated no-fence mode.
        #[tokio::test]
        async fn should_allow_the_outside_write_when_auto_and_fenced_flag_on() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("auto-allowed").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));

            // When
            let result = write_outside(PermissionMode::Auto, workspace, &target).await;

            // Then
            assert!(
                !result.is_error,
                "auto mode must stay unfenced: {}",
                output_text(&result)
            );
            assert!(target.exists(), "the outside write must land in auto mode");
            let _ = std::fs::remove_file(&target);
        }

        /// Given a yolo session and no fence flag, when the Bash tool writes
        /// outside the workspace, then the write succeeds — the fence is
        /// dark by default, and this control proves the yolo denial above
        /// is the fence's doing.
        #[tokio::test]
        async fn should_not_fence_when_the_flag_is_absent() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("flag-absent").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));

            // When
            let result = write_outside(PermissionMode::Yolo, workspace, &target).await;

            // Then
            assert!(
                !result.is_error,
                "without the flag nothing may be fenced: {}",
                output_text(&result)
            );
            assert!(target.exists(), "the unfenced outside write must land");
            let _ = std::fs::remove_file(&target);
        }

        /// The exact conditional marker a fenced failure closes with
        /// (P-006 M1 Task 4). The tone is conditional on purpose: a fenced
        /// session's ordinary failures (compile errors, exit-1 greps) are
        /// the common case, and the fence denial cannot be told apart from
        /// them at this layer.
        const FENCED_FAILURE_MARKER: &str = "[command-fence] if this failure was a denied \
            file-write outside the authorized roots, request the directory via \
            RequestDirectoryGrant or rework inside the workspace";

        /// Run `command` as a background task through a fresh fenced tool,
        /// wait for the task to settle, and return the task's accumulated
        /// output.
        async fn run_in_background(
            tasks: Arc<TaskManager>,
            mode: PermissionMode,
            workspace: Arc<WorkspacePaths>,
            command: &str,
        ) -> (ToolResult, crate::task::TaskStatus, String) {
            let permission_manager = Arc::new(PermissionManager::new(mode, vec![]));
            let tool = BashTool::new(
                Arc::clone(&tasks),
                "agent-test".to_string(),
                "session-test".to_string(),
                local_process(),
                Vec::new(),
                None,
            )
            .with_command_fence(permission_manager, workspace, None);
            let result = execute_tool(
                &tool,
                serde_json::json!({ "command": command, "run_in_background": true }),
            )
            .await;
            let task_id = extract_task_id(&output_text(&result));
            let settled = tasks.wait_for_completion(&task_id, 15).await;
            assert_eq!(settled, WaitResult::Completed, "the task must settle");
            let task = tasks.get(&task_id).expect("task is registered");
            let output = tasks.output(&task_id).expect("task output").full_output;
            (result, task.status, output)
        }

        /// Submit `echo x > target` as a background run through a fresh
        /// fenced tool, wait for the task to settle, and return the task's
        /// accumulated output.
        async fn write_outside_in_background(
            tasks: Arc<TaskManager>,
            mode: PermissionMode,
            workspace: Arc<WorkspacePaths>,
            target: &std::path::Path,
        ) -> (ToolResult, crate::task::TaskStatus, String) {
            run_in_background(tasks, mode, workspace, &format!("echo x > {target:?}")).await
        }

        /// Given a yolo session with the fence opted in, when the Bash tool
        /// runs the outside write in the BACKGROUND, then the task fails and
        /// the file never appears — the background face consults the same
        /// policy as the foreground one.
        #[tokio::test]
        async fn should_fail_the_outside_write_when_yolo_and_fenced_in_background() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("bg-yolo-deny").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tasks = Arc::new(TaskManager::new());

            // When
            let (started, status, output) =
                write_outside_in_background(tasks, PermissionMode::Yolo, workspace, &target).await;

            // Then
            assert!(
                !started.is_error,
                "the run starts: {}",
                output_text(&started)
            );
            assert!(
                matches!(status, crate::task::TaskStatus::Completed { exit_code } if exit_code != 0),
                "the denied background write must settle non-zero, was {status:?}: {output}"
            );
            assert!(
                !target.exists(),
                "the outside file must not be created: {output}"
            );
        }

        /// Given a yolo session and no fence flag, when the Bash tool runs
        /// the outside write in the background, then the task succeeds and
        /// the file lands — the control proving the background denial above
        /// is the fence's doing, not background-run behavior.
        #[tokio::test]
        async fn should_not_fence_a_background_write_when_the_flag_is_absent() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("bg-flag-absent").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tasks = Arc::new(TaskManager::new());

            // When
            let (_started, status, output) =
                write_outside_in_background(tasks, PermissionMode::Yolo, workspace, &target).await;

            // Then
            assert_eq!(
                status,
                crate::task::TaskStatus::Completed { exit_code: 0 },
                "without the flag the background write must succeed: {output}"
            );
            assert!(target.exists(), "the unfenced background write must land");
            let _ = std::fs::remove_file(&target);
        }

        /// Given an auto-mode session with the fence flag on, when the Bash
        /// tool runs the outside write in the background, then it lands —
        /// auto is the no-fence mode on the background face too.
        #[tokio::test]
        async fn should_allow_a_background_outside_write_when_auto_and_fenced_flag_on() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let target = outside_scratch_dir("bg-auto-allowed").join("f.txt");
            let _ = std::fs::remove_file(&target);
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tasks = Arc::new(TaskManager::new());

            // When
            let (_started, status, output) =
                write_outside_in_background(tasks, PermissionMode::Auto, workspace, &target).await;

            // Then
            assert_eq!(
                status,
                crate::task::TaskStatus::Completed { exit_code: 0 },
                "auto mode must stay unfenced: {output}"
            );
            assert!(target.exists(), "the auto-mode background write must land");
            let _ = std::fs::remove_file(&target);
        }

        /// Given a fenced yolo session (flag on, empty whitelist), when the
        /// Bash tool runs a failing command that touches no outside path
        /// (`exit 7`), then the result closes with the conditional
        /// fence-denial marker — the fence was active for the run and the
        /// run failed.
        #[tokio::test]
        async fn should_append_the_conditional_marker_when_a_fenced_command_fails() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Yolo, workspace);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": "exit 7" })).await;

            // Then
            assert!(result.is_error, "exit 7 is a failure: {result:?}");
            assert!(
                output_text(&result).ends_with(FENCED_FAILURE_MARKER),
                "a fenced failure must close with the conditional marker, was: {:?}",
                output_text(&result)
            );
        }

        /// Given the same fenced yolo session, when the command succeeds,
        /// then no marker appears — a successful run needs no remedy hint.
        #[tokio::test]
        async fn should_not_append_the_marker_when_a_fenced_command_succeeds() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Yolo, workspace);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": "echo ok" })).await;

            // Then
            assert!(!result.is_error, "echo ok succeeds: {result:?}");
            assert!(
                !output_text(&result).contains("[command-fence]"),
                "a successful run must not carry the marker, was: {:?}",
                output_text(&result)
            );
        }

        /// Given a DARK session (no flag, no config), when a command fails,
        /// then no marker appears — an unfenced session never hints at a
        /// fence that was not there.
        #[tokio::test]
        async fn should_not_append_the_marker_when_an_unfenced_command_fails() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Yolo, workspace);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": "exit 7" })).await;

            // Then
            assert!(result.is_error, "exit 7 is a failure: {result:?}");
            assert!(
                !output_text(&result).contains("[command-fence]"),
                "an unfenced failure must not carry the marker, was: {:?}",
                output_text(&result)
            );
        }

        /// Given an auto-mode session with the fence flag on, when a command
        /// runs, then its result note carries the auto-bypass marker (the
        /// turn flow's telemetry seam) — auto ran unfenced by decision, and
        /// the seam is what records it.
        #[tokio::test]
        async fn should_carry_the_auto_bypass_marker_when_auto_and_fenced_flag_on() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Auto, workspace);
            let command = "echo ok";
            let expected_hash = crate::turn_flow::command_fence_telemetry::command_hash(command);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": command })).await;

            // Then
            assert_eq!(
                result.note.as_deref(),
                Some(
                    crate::turn_flow::command_fence_telemetry::auto_bypass_note_suffix(
                        expected_hash
                    )
                    .as_str()
                ),
                "the auto run must hand the bypass decision to the turn flow"
            );
        }

        /// Given a yolo session with the fence on, when a command runs, then
        /// its note stays empty — a fenced run has nothing to report.
        #[tokio::test]
        async fn should_not_carry_the_auto_bypass_marker_when_yolo_and_fenced() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Yolo, workspace);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": "echo ok" })).await;

            // Then
            assert!(!result.is_error, "{result:?}");
            assert_eq!(result.note, None, "a fenced run must not claim a bypass");
        }

        /// Given an auto-mode session with the fence DARK, when a command
        /// runs, then its note stays empty — a dark fence is not a bypass.
        #[tokio::test]
        async fn should_not_carry_the_auto_bypass_marker_when_auto_and_the_gate_is_closed() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.remove(FENCE_FLAG);
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tool = fenced_bash_tool(PermissionMode::Auto, workspace);

            // When
            let result = execute_tool(&tool, serde_json::json!({ "command": "echo ok" })).await;

            // Then
            assert_eq!(result.note, None, "a dark fence must report nothing");
        }

        /// Given a fenced yolo session, when a background command fails, then
        /// the task's accumulated output closes with the conditional marker —
        /// the background face's notification quotes that output, so the
        /// model sees the hint through the settlement it reads.
        #[tokio::test]
        async fn should_append_the_conditional_marker_to_a_fenced_background_failure() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tasks = Arc::new(TaskManager::new());

            // When
            let (_started, status, output) = run_in_background(
                Arc::clone(&tasks),
                PermissionMode::Yolo,
                workspace,
                "exit 7",
            )
            .await;

            // Then
            assert!(
                matches!(status, crate::task::TaskStatus::Completed { exit_code } if exit_code != 0),
                "exit 7 must settle non-zero, was {status:?}: {output}"
            );
            assert!(
                output.trim_end().ends_with(FENCED_FAILURE_MARKER),
                "the background failure must close with the conditional marker, was: {output:?}"
            );
        }

        /// Given a fenced yolo session, when a background command succeeds,
        /// then the task output carries no marker.
        #[tokio::test]
        async fn should_not_append_the_conditional_marker_to_a_fenced_background_success() {
            // Given
            let mut env = mirri_test_support::env::async_lock().await;
            env.set(FENCE_FLAG, "1");
            let ws = tempfile::tempdir().unwrap();
            let workspace = Arc::new(WorkspacePaths::new(ws.path().to_path_buf()));
            let tasks = Arc::new(TaskManager::new());

            // When
            let (_started, status, output) = run_in_background(
                Arc::clone(&tasks),
                PermissionMode::Yolo,
                workspace,
                "echo ok",
            )
            .await;

            // Then
            assert_eq!(status, crate::task::TaskStatus::Completed { exit_code: 0 });
            assert!(
                !output.contains("[command-fence]"),
                "a background success must not carry the marker, was: {output:?}"
            );
        }
    }
}
