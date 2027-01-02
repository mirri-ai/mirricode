//! The 23 default permission policies.
//!
//! Each policy is a zero-sized struct implementing [`PermissionPolicy`] (or
//! holds an `Arc` to a service it consults). The policies are evaluated in
//! order by [`PermissionManager::evaluate`](super::PermissionManager::evaluate);
//! the first non-[`Pass`](PermissionPolicyResult::Pass) result wins.
//!
//! No hook policy lives in this chain (v2 parity): the `PreToolUse` external
//! hook fires once at the tool-executor boundary
//! ([`TurnFlowHooks::prepare_tool_execution`](crate::turn_flow::TurnFlowHooks)),
//! and `PermissionRequest` / `PermissionResult` are observation-only events.
//!
//! ## Chain order (highest priority first)
//!
//! 1.  `CreateScheduledTaskNeverAutoApprovePolicy` — workspace task
//!     creation → never-auto-approve ask.
//! 2.  `RequestDirectoryGrantAskPolicy` — the fence upgrade application →
//!     grant ask (auto mode → deny; ADR-002).
//! 3.  `AgentSwarmExclusiveDenyPolicy` — swarm mode: deny the `Agent` tool.
//! 4.  `AutoModeAskUserQuestionDenyPolicy` — auto mode + AskUserQuestion → deny.
//! 5.  `PlanModeGuardDenyPolicy` — plan mode: deny everything except the
//!     read-only / plan-control allow-list.
//! 6.  `UserConfiguredDenyPolicy` — user deny rule → deny.
//! 7.  `PrivateNetworkFetchDenyPolicy` — FetchURL to a cloud metadata
//!     endpoint → deny (ADR-010).
//! 8.  `PrivateNetworkFetchAskPolicy` — FetchURL to a private-network
//!     target → ask (ADR-010; fires in every mode).
//! 9.  `AutoModeApprovePolicy` — auto mode → approve.
//! 10. `BashExecutionDirectoryAskPolicy` — explicit Bash `cwd` / `cd`
//!     target outside the sandbox → ask (before any approval-based
//!     auto-grant, US-BH10).
//! 11. `SessionApprovalHistoryPolicy` — "approve for session" memory → approve.
//! 12. `UserConfiguredAskPolicy` — user ask rule → ask.
//! 13. `UserConfiguredAllowPolicy` — user allow rule → approve.
//! 14. `ExitPlanModeReviewAskPolicy` — ExitPlanMode review → ask.
//! 15. `GoalStartReviewAskPolicy` — CreateGoal start → ask.
//! 16. `PlanModeToolApprovePolicy` — EnterPlanMode/ExitPlanMode → approve.
//! 17. `SensitiveFileAccessAskPolicy` — sensitive file access → ask.
//! 18. `GitControlPathAccessAskPolicy` — `.git/` access → ask.
//! 19. `YoloModeApprovePolicy` — yolo mode → approve.
//! 20. `SwarmModeAgentSwarmApprovePolicy` — swarm mode + AgentSwarm → ask.
//! 21. `WorkspaceBoundaryPolicy` — outside-sandbox paths → ask / `path:` rules.
//! 22. `DefaultToolApprovePolicy` — default-approve tool list → approve.
//! 23. `GitCwdWriteApprovePolicy` — write to `.git/` → ask.
//! 24. `FallbackAskPolicy` — fallback → ask.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use globset::Glob;

use crate::cron::AGENT_CRON_FIRE_GATE;
use crate::plan::PlanManager;
use crate::swarm::SwarmModeService;
use crate::tool::{AccessKind, AccessOperation, ToolInputDisplay};
use crate::tools::{PathClassification, WorkspacePaths};

use super::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Appended to every denied/cancelled outside-sandbox authorization outcome.
/// Hard contract (plan §2): sandbox/permission messages must never point the
/// model at an alternative access route — the only legitimate path is asking
/// the user.
pub const OUTSIDE_SANDBOX_DENIAL_CONTRACT: &str = "NEVER attempt to access this path \
    through any other means (other tools, shell commands, sub-agents, or alternate path \
    spellings). If the task genuinely requires it, ask the user directly and respect \
    their decision.";

/// Tools that are approved by default (read-only / safe tools).
const DEFAULT_APPROVE_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "ReadMediaFile",
    "TodoList",
    "TaskList",
    "TaskOutput",
    // C1: the one-shot session timer is the model's own self-timing
    // turf — a fired turn setting the NEXT timer (the capped
    // set-next-timer-at-fire pattern) must not need a human in the loop.
    "SetTimer",
    "WebSearch",
    "FetchURL",
    "Agent",
    "AskUserQuestion",
    "Skill",
    "GetGoal",
    "SetGoalBudget",
    "UpdateGoal",
    "select_tools",
];

/// Check whether a file path points to a sensitive file.
///
/// Sensitive files include:
/// - `.env` files (except `.env.example`, `.env.sample`, `.env.template`).
/// - SSH private keys (`id_rsa`, `id_ed25519`, `id_ecdsa` without `.pub`).
/// - Files containing "credentials" in the name.
/// - `.aws/credentials` and `.gcp/credentials` paths.
///
/// **Separator-agnostic on purpose.** The path here is a *display* spelling
/// (canonical Windows paths use `\`, POSIX ones `/`), so splitting on `/`
/// alone made every check below fail on Windows: the basename became the
/// whole path and `.git` / `.aws` component matches never fired. A sensitive
/// gate that silently never matches is worse than no gate — `.env` reads
/// then reach YOLO's blanket approval.
fn is_sensitive_file(path: &str) -> bool {
    let path = path.to_lowercase();
    let basename = path.rsplit(['/', '\\']).next().unwrap_or(&path);

    // .env files (except .env.example/.sample/.template)
    if basename.starts_with(".env") {
        return !basename.ends_with(".example")
            && !basename.ends_with(".sample")
            && !basename.ends_with(".template");
    }

    // SSH private keys
    if basename.starts_with("id_rsa")
        || basename.starts_with("id_ed25519")
        || basename.starts_with("id_ecdsa")
    {
        return !basename.ends_with(".pub");
    }

    // Credentials files
    if basename.contains("credentials") {
        return true;
    }

    // .aws/credentials, .gcp/credentials — matched per path COMPONENT so the
    // check holds for either separator (and does not fire on a filename that
    // merely contains the substring).
    let components: Vec<&str> = path.split(['/', '\\']).collect();
    components
        .windows(2)
        .any(|pair| matches!(pair, [".aws" | ".gcp", "credentials"]))
}

/// Check whether a file path is inside a `.git` control directory.
///
/// Component-split on both separators for the same reason as
/// [`is_sensitive_file`]: on Windows a `/`-only split never sees a `.git`
/// component, so the git-control gate silently never fired.
fn is_git_control_path(path: &str) -> bool {
    path.split(['/', '\\']).any(|component| component == ".git")
}

// ---------------------------------------------------------------------------
// Policy 1: swarm mode denies subagent spawning
// ---------------------------------------------------------------------------

/// Deny the `Agent` tool (subagent spawning) while swarm mode is active.
///
/// In swarm mode all subagent work must go through `AgentSwarm`; a bare
/// `Agent` spawn would bypass the swarm-batch coordination, so it is denied.
///
/// The TypeScript original also enforces `AgentSwarm` batch exclusivity
/// (one `AgentSwarm` call per model response, alone in its batch). That
/// check needs the whole batch, which the per-call
/// [`PermissionPolicyContext`] does not carry — it is enforced at the batch
/// level, not here.
pub struct AgentSwarmExclusiveDenyPolicy {
    swarm_mode: Option<Arc<Mutex<SwarmModeService>>>,
}

impl AgentSwarmExclusiveDenyPolicy {
    /// Create the policy. Pass `None` when no swarm-mode state is available —
    /// the policy then always passes.
    pub fn new(swarm_mode: Option<Arc<Mutex<SwarmModeService>>>) -> Self {
        Self { swarm_mode }
    }
}

impl PermissionPolicy for AgentSwarmExclusiveDenyPolicy {
    fn name(&self) -> &str {
        "agent-swarm-exclusive-deny"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let Some(swarm_mode) = &self.swarm_mode else {
            return PermissionPolicyResult::Pass;
        };
        let swarm_mode = swarm_mode.lock().unwrap_or_else(|e| e.into_inner());
        if !swarm_mode.is_active() {
            return PermissionPolicyResult::Pass;
        }
        if ctx.tool_name.eq_ignore_ascii_case("agent") {
            return PermissionPolicyResult::Deny {
                reason: Some("agent-swarm-exclusive-deny".into()),
                message: Some(
                    "Swarm mode is active: the Agent tool (subagent spawning) is not allowed. \
                     Use AgentSwarm to run subagents in swarm mode."
                        .into(),
                ),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 3: auto mode + AskUserQuestion → deny
// ---------------------------------------------------------------------------

pub struct AutoModeAskUserQuestionDenyPolicy;
impl PermissionPolicy for AutoModeAskUserQuestionDenyPolicy {
    fn name(&self) -> &str {
        "auto-mode-ask-user-question-deny"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.mode == PermissionMode::Auto && ctx.tool_name == "AskUserQuestion" {
            return PermissionPolicyResult::Deny {
                reason: Some("auto-mode-ask-user-question".into()),
                message: Some("AskUserQuestion is not allowed in auto mode".into()),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 4: plan mode guard → deny
// ---------------------------------------------------------------------------

/// Tools permitted while plan mode is active.
///
/// Plan mode is read-only: the agent may inspect the workspace (`read`,
/// `glob`, `grep`), ask the user clarifying questions (`AskUserQuestion` —
/// the injected plan-mode reminders instruct the model to use it), and
/// manage plan mode itself (`EnterPlanMode`/`ExitPlanMode`). Everything
/// else — writes, executions, scheduling, sub-agents — is denied until
/// the plan is submitted via `ExitPlanMode`.
///
/// The list carries both spellings because tool names are compared with
/// `eq_ignore_ascii_case`, which bridges casing (`read`↔`Read`) but not
/// underscores (`exit_plan_mode`↔`ExitPlanMode`) — and the rust builtins
/// are PascalCase. The snake_case entries stay for wire/protocol callers
/// that use the TS spelling.
const PLAN_MODE_ALLOWED_TOOLS: &[&str] = &[
    "enter_plan_mode",
    "exit_plan_mode",
    "EnterPlanMode",
    "ExitPlanMode",
    "AskUserQuestion",
    "read",
    "glob",
    "grep",
];

/// Deny every tool outside the plan-mode allow-list while plan mode is
/// active.
pub struct PlanModeGuardDenyPolicy {
    plan: Option<Arc<PlanManager>>,
}

impl PlanModeGuardDenyPolicy {
    /// Create the policy. Pass `None` when no plan manager is available —
    /// the policy then always passes.
    pub fn new(plan: Option<Arc<PlanManager>>) -> Self {
        Self { plan }
    }
}

impl PermissionPolicy for PlanModeGuardDenyPolicy {
    fn name(&self) -> &str {
        "plan-mode-guard-deny"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let Some(plan) = &self.plan else {
            return PermissionPolicyResult::Pass;
        };
        if !plan.is_active() {
            return PermissionPolicyResult::Pass;
        }
        if PLAN_MODE_ALLOWED_TOOLS
            .iter()
            .any(|allowed| ctx.tool_name.eq_ignore_ascii_case(allowed))
        {
            return PermissionPolicyResult::Pass;
        }
        PermissionPolicyResult::Deny {
            reason: Some("plan-mode-guard-deny".into()),
            message: Some(format!(
                "Plan mode is active. Only read-only tools (Read, Grep, Glob), AskUserQuestion, \
                 and plan-mode controls (EnterPlanMode, ExitPlanMode) are allowed. '{tool}' is not \
                 permitted while in plan mode.",
                tool = ctx.tool_name,
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Policy 5: user deny rule matches → deny
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct UserConfiguredDenyPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
}
impl UserConfiguredDenyPolicy {
    pub fn new(workspace_paths: Option<Arc<WorkspacePaths>>) -> Self {
        Self { workspace_paths }
    }
}
impl PermissionPolicy for UserConfiguredDenyPolicy {
    fn name(&self) -> &str {
        "user-configured-deny"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let user_scopes = [RuleScope::TurnOverride, RuleScope::Project, RuleScope::User];
        for rule in ctx.rules.iter() {
            if rule.decision != RuleDecision::Deny {
                continue;
            }
            if !user_scopes.contains(&rule.scope) {
                continue;
            }
            if match_permission_rule(
                &rule.pattern,
                ctx.tool_name,
                command_rule_matcher(ctx, self.workspace_paths.as_deref()).as_deref(),
            ) {
                return PermissionPolicyResult::Deny {
                    reason: rule.reason.clone(),
                    message: Some(format!("Denied by rule: {}", rule.pattern)),
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 5: cloud-metadata FetchURL → deny (ADR-010)
// ---------------------------------------------------------------------------

/// Deny FetchURL calls targeting cloud metadata endpoints (ADR-010).
///
/// The metadata endpoints (`169.254.169.254`, `fd00:ec2::254`) expose
/// cloud credentials to anything that can reach them; a model "approval"
/// of such a fetch is almost certainly induced by prompt injection, so
/// no approval path exists. The denial carries the NEVER-bypass
/// behavioral contract.
pub struct PrivateNetworkFetchDenyPolicy;

impl PermissionPolicy for PrivateNetworkFetchDenyPolicy {
    fn name(&self) -> &str {
        "private-network-fetch-deny"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name != "FetchURL" {
            return PermissionPolicyResult::Pass;
        }
        let Some((crate::tools::net_class::NetClass::Metadata, ips)) = &ctx.net_class else {
            return PermissionPolicyResult::Pass;
        };
        PermissionPolicyResult::Deny {
            reason: Some("cloud-metadata-endpoint".into()),
            message: Some(format!(
                "Refusing to fetch cloud metadata endpoint \"{ip}\" — permanently blocked to protect credentials. \
                 NEVER attempt to reach it through any other means (other tools, shell commands, sub-agents, \
                 or alternate spellings). If the task genuinely requires it, ask the user directly and respect \
                 their decision.",
                ip = ips.first().map(|i| i.to_string()).unwrap_or_default()
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Policy 6: private-network FetchURL → ask (ADR-010)
// ---------------------------------------------------------------------------

/// Ask for approval on private-network FetchURL targets (ADR-010).
///
/// Fires in EVERY permission mode (it sits ahead of the auto/yolo
/// approve policies): a private-address fetch has ambiguous intent
/// (model-induced SSRF or a genuine user delegation), so the user — not
/// the mode — decides.
///
/// Exemption self-check (ADR-010 decision 3): before asking, the policy
/// consults the session-approval memory and user allow rules for the
/// call's host facet (`FetchURL(host:<host>)`, port-insensitive). On a
/// hit it Passes, and the chain-level approval comes from
/// `DefaultToolApprovePolicy` (`FetchURL` is in `DEFAULT_APPROVE_TOOLS`)
/// — NOT from `SessionApprovalHistoryPolicy`/`UserConfiguredAllowPolicy`,
/// whose `match_permission_rule(..., None)` never matches parameterized
/// patterns. `FetchURL` must therefore stay in `DEFAULT_APPROVE_TOOLS`.
///
/// Allow-rule matching is a literal host comparison, not a glob: a
/// pattern like `FetchURL(host:*.internal)` does NOT match (glob support
/// for host facets is future work). User deny rules (bare `FetchURL`)
/// still win — they sit at chain position 4, ahead of this policy. User
/// ask rules for the facet are shadowed by this ask (same terminal
/// outcome); parameterized ask rules don't match at all today
/// (pre-existing DSL limitation).
pub struct PrivateNetworkFetchAskPolicy;

type CommandRuleMatcher<'a> = Box<dyn Fn(&str) -> bool + 'a>;

/// Matcher for parameterized rules of shell tools: tests the rule's argument
/// pattern against the call's command text. `None` when the call carries no
/// command text, so parameterized rules stay unmatched for other tools.
///
/// With a wired sandbox, statically resolvable in-workspace `cd` segments are
/// stripped from the match string (the execution directory is reviewed by
/// `BashExecutionDirectoryAskPolicy`, so it must not pollute rule matching);
/// unresolvable targets stay as ordinary segments. The literal command is
/// tried first, then the stripped form — literal-first is deliberate
/// back-compat: rules written with `cd` prefixes (deny/ask rules mentioning
/// `cd` among them) keep firing.
fn command_rule_matcher<'a>(
    ctx: &'a PermissionPolicyContext,
    workspace: Option<&WorkspacePaths>,
) -> Option<CommandRuleMatcher<'a>> {
    let command = ctx.command_text?;
    let stripped = workspace
        .map(|ws| super::command_facet::strip_resolved_dir_segments(command, ws))
        .filter(|s| !s.is_empty() && s != command);
    Some(Box::new(move |pattern: &str| {
        super::command_facet::command_matches_pattern(command, pattern)
            || stripped
                .as_deref()
                .is_some_and(|s| super::command_facet::command_matches_pattern(s, pattern))
    }))
}

/// Extract the host from a `FetchURL(host:<host>)` facet string; when the
/// approval rule is not that shape, fall back to the `url` argument.
fn fetch_host_from_ctx(ctx: &PermissionPolicyContext) -> Option<String> {
    if let Some(host) = ctx
        .approval_rule
        .strip_prefix("FetchURL(host:")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return Some(host.to_string());
    }
    ctx.args
        .get("url")
        .and_then(|value| value.as_str())
        .and_then(crate::tools::net_class::host_of_url)
}

/// The model-created cron task budget gate (SDR-006 / D-M8, stage-1
/// batch-1 S8, migrated to SetTimer by cron-improvement C1): a timer
/// whose declared fire budget (recurring `max_fires`, or 1 for a
/// one-shot) exceeds [`AGENT_CRON_FIRE_GATE`], or that declares no cap
/// at all, cannot pass silently through any permission mode — a small
/// budget (<= gate, or one-shot) is the model's legitimate self-timing
/// home turf and passes; above it:
/// - an answerable posture (Manual / Yolo) ASKS — the user can approve
///   or reject the plan and its budget;
/// - Auto mode is DENIED (spec A.2a: the auto posture DENIES over-gate
///   creations — deliberately NOT auto-approving; the receipt carries
///   the gate value, why retrying at this posture cannot reach a higher
///   budget, and the reroute paths);
/// - a cron-fired turn is DENIED (no user present can approve).
///
/// `SetTimer` is one-shot by construction (delay + message only — the
/// recurring/max_fires arms cannot be declared at all), so every call
/// rides the one-shot budget (1) and PASSES; the gate is kept for the
/// mechanical defense family (a future budget-bearing timer shape
/// inherits the same posture).
/// Non-`SetTimer` tools pass — the gate judges only the declared
/// budget of the timer call.
pub struct AgentCronBudgetGatePolicy;

impl PermissionPolicy for AgentCronBudgetGatePolicy {
    fn name(&self) -> &str {
        "agent-cron-budget-gate"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name != "SetTimer" {
            return PermissionPolicyResult::Pass;
        }
        // The declared budget: a one-shot fires once by construction; a
        // recurring task's budget is its declared `max_fires` — `None`
        // means unbounded (the most dangerous shape).
        let recurring = ctx
            .args
            .get("recurring")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let declared = ctx
            .args
            .get("max_fires")
            .or_else(|| ctx.args.get("maxFires"))
            .and_then(serde_json::Value::as_u64);

        // m3: `recurring=false` + a declared `max_fires` is a caller bug
        // (`add`'s validation rejects it) — deny here, whatever the
        // origin, so a Manual user is never asked to approve a doomed
        // call.
        if !recurring && declared.is_some() {
            return PermissionPolicyResult::Deny {
                reason: Some("agent-cron-budget-gate:one-shot-with-budget".to_string()),
                message: Some(
                    "一次性任务无此参数（one-shot 恰好触发一次，max_fires 仅适用于循环任务）"
                        .to_string(),
                ),
            };
        }

        let budget = if recurring { declared } else { Some(1) };

        // Within the gate (or a one-shot): pass — the mode policies
        // downstream decide the rest as for any tool.
        let within_gate = budget.is_some_and(|budget| budget <= AGENT_CRON_FIRE_GATE as u64);
        if within_gate {
            return PermissionPolicyResult::Pass;
        }

        // Over the gate or unbounded: split by answerable posture.
        let plan = ctx
            .args
            .get("cron")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        match ctx.turn_origin {
            crate::permission::TurnOriginContext::Cron {
                workspace: true, ..
            } => PermissionPolicyResult::Deny {
                reason: Some("agent-cron-budget-gate:workspace-run".to_string()),
                message: Some(agent_cron_gate_denial(declared)),
            },
            _ => match ctx.mode {
                PermissionMode::Manual | PermissionMode::Yolo => PermissionPolicyResult::Ask {
                    reason: Some(format!(
                        "SetTimer budget gate: plan '{plan}' declares {} — \
                             over the unattended-safe gate of {AGENT_CRON_FIRE_GATE} \
                             fires (or no cap); approve to allow the full budget",
                        declared
                            .map(|max| format!("{max} fires"))
                            .unwrap_or_else(|| "no cap".to_string())
                    )),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: true,
                    never_auto_approve: false,
                },
                PermissionMode::Auto => PermissionPolicyResult::Deny {
                    reason: Some("agent-cron-budget-gate:auto-mode".to_string()),
                    message: Some(agent_cron_gate_denial(declared)),
                },
            },
        }
    }
}

/// The over-gate denial receipt (spec A.2a three elements): the gate
/// value, why this posture cannot reach a higher budget by retrying, and
/// the reroute paths.
fn agent_cron_gate_denial(declared: Option<u64>) -> String {
    format!(
        "SetTimer 拒绝：声明的触发预算（{}）超过无人审批安全门槛 {AGENT_CRON_FIRE_GATE} 次\
         （或未声明上限）。当前执行姿态下更高预算不可达成，重试不会改变该结果。\
         改道路径：创建符合门槛（≤ {AGENT_CRON_FIRE_GATE} 次或一次性）的任务并告知用户，\
         或请用户从管理面直接创建。",
        declared
            .map(|max| format!("{max} 次"))
            .unwrap_or_else(|| "无上限".to_string())
    )
}

/// First three IP addresses joined by commas, ` (+N)` when more than three.
fn summarize_ips(ips: &[std::net::IpAddr]) -> String {
    let head = ips
        .iter()
        .take(3)
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if ips.len() > 3 {
        format!("{head} (+{})", ips.len() - 3)
    } else {
        head
    }
}

/// The hint of a protected-area ask (SDR-009 decision 4): the same
/// user-facing sentence the ask reason carries, wrapped in the
/// non-constructible-blank type so the payload's "hint is never blank"
/// invariant holds by construction.
fn protected_area_hint(text: &str) -> ApprovalHint {
    ApprovalHint::ProtectedArea {
        text: NonEmptyString::new(text).expect("the protected-dir hint is a non-empty constant"),
    }
}

impl PermissionPolicy for PrivateNetworkFetchAskPolicy {
    fn name(&self) -> &str {
        "private-network-fetch-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name != "FetchURL" {
            return PermissionPolicyResult::Pass;
        }
        let Some((crate::tools::net_class::NetClass::Askable, ips)) = &ctx.net_class else {
            return PermissionPolicyResult::Pass;
        };
        let Some(host) = fetch_host_from_ctx(ctx) else {
            return PermissionPolicyResult::Pass;
        };

        // Exemption self-check (ADR-010 decision 3): the session-approval
        // memory or a user allow rule covering the call's host facet
        // suppresses the ask.
        if ctx.session_approvals.contains(ctx.approval_rule)
            || ctx
                .session_approvals
                .contains(&format!("FetchURL(host:{host})"))
        {
            return PermissionPolicyResult::Pass;
        }
        let user_scopes = [RuleScope::TurnOverride, RuleScope::Project, RuleScope::User];
        let facet_hit = |rule: &PermissionRule| {
            rule.decision == RuleDecision::Allow
                && user_scopes.contains(&rule.scope)
                && match_permission_rule(
                    &rule.pattern,
                    "FetchURL",
                    Some(&|arg: &str| arg == format!("host:{host}")),
                )
        };
        if ctx.rules.iter().any(facet_hit) {
            return PermissionPolicyResult::Pass;
        }

        // Report the segment of the address that triggered the ask (the
        // first Askable one), not the first resolved IP — the first may be
        // public while a later one is private. Metadata never reaches here
        // (the deny policy ahead of it intercepts it), so Askable is the
        // strictest class in this list.
        let trigger_ip = ips
            .iter()
            .find(|ip| {
                crate::tools::net_class::classify_ip(ip)
                    == crate::tools::net_class::NetClass::Askable
            })
            .or_else(|| ips.first());
        let class_name = match trigger_ip {
            Some(ip) => crate::tools::net_class::segment_name(ip),
            None => "private",
        };
        PermissionPolicyResult::Ask {
            reason: Some(format!(
                "private-network fetch: host '{host}' resolves to {} ({class_name})",
                summarize_ips(ips)
            )),
            grant_dir: None,
            // SDR-009 decision 4: the parameters show a URL, not where it
            // actually points — the resolution is exactly the "fact the
            // parameters cannot reveal" the hint vocabulary exists for.
            hint: Some(ApprovalHint::ResolvedFact {
                text: NonEmptyString::new(format!(
                    "this address resolves to a private-network host ({}: {class_name}), \
                     so the request reaches the local network rather than the public internet",
                    summarize_ips(ips)
                ))
                .expect("the resolution hint sentence carries a literal prefix"),
            }),
            deny_when_unattended: true,
            never_auto_approve: false,
        }
    }
}

pub struct AutoModeApprovePolicy;
impl PermissionPolicy for AutoModeApprovePolicy {
    fn name(&self) -> &str {
        "auto-mode-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.mode == PermissionMode::Auto {
            return PermissionPolicyResult::Approve {
                reason: Some("auto-mode".into()),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 7: session-approval memory matches → approve
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct SessionApprovalHistoryPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
}
impl SessionApprovalHistoryPolicy {
    pub fn new(workspace_paths: Option<Arc<WorkspacePaths>>) -> Self {
        Self { workspace_paths }
    }
}
impl PermissionPolicy for SessionApprovalHistoryPolicy {
    fn name(&self) -> &str {
        "session-approval-history"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        for pattern in ctx.session_approvals {
            if match_permission_rule(
                pattern,
                ctx.tool_name,
                command_rule_matcher(ctx, self.workspace_paths.as_deref()).as_deref(),
            ) {
                return PermissionPolicyResult::Approve {
                    reason: Some("approve for session".into()),
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 8: user ask rule matches → ask
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct UserConfiguredAskPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
}
impl UserConfiguredAskPolicy {
    pub fn new(workspace_paths: Option<Arc<WorkspacePaths>>) -> Self {
        Self { workspace_paths }
    }
}
impl PermissionPolicy for UserConfiguredAskPolicy {
    fn name(&self) -> &str {
        "user-configured-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let user_scopes = [RuleScope::TurnOverride, RuleScope::Project, RuleScope::User];
        for rule in ctx.rules.iter() {
            if rule.decision != RuleDecision::Ask {
                continue;
            }
            if !user_scopes.contains(&rule.scope) {
                continue;
            }
            if match_permission_rule(
                &rule.pattern,
                ctx.tool_name,
                command_rule_matcher(ctx, self.workspace_paths.as_deref()).as_deref(),
            ) {
                return PermissionPolicyResult::Ask {
                    reason: rule
                        .reason
                        .clone()
                        .or_else(|| Some(format!("Ask rule: {}", rule.pattern))),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 9: user allow rule matches → approve
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct UserConfiguredAllowPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
}
impl UserConfiguredAllowPolicy {
    pub fn new(workspace_paths: Option<Arc<WorkspacePaths>>) -> Self {
        Self { workspace_paths }
    }
}
impl PermissionPolicy for UserConfiguredAllowPolicy {
    fn name(&self) -> &str {
        "user-configured-allow"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let user_scopes = [RuleScope::TurnOverride, RuleScope::Project, RuleScope::User];
        for rule in ctx.rules.iter() {
            if rule.decision != RuleDecision::Allow {
                continue;
            }
            if !user_scopes.contains(&rule.scope) {
                continue;
            }
            if match_permission_rule(
                &rule.pattern,
                ctx.tool_name,
                command_rule_matcher(ctx, self.workspace_paths.as_deref()).as_deref(),
            ) {
                return PermissionPolicyResult::Approve {
                    reason: rule.reason.clone(),
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 10: ExitPlanMode review → ask
// ---------------------------------------------------------------------------

pub struct ExitPlanModeReviewAskPolicy;
impl PermissionPolicy for ExitPlanModeReviewAskPolicy {
    fn name(&self) -> &str {
        "exit-plan-mode-review-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name == "ExitPlanMode"
            && let ToolInputDisplay::PlanReview { .. } = ctx.display
            && ctx.mode != PermissionMode::Auto
        {
            return PermissionPolicyResult::Ask {
                reason: Some("plan-review".into()),
                grant_dir: None,
                hint: None,
                deny_when_unattended: false,
                never_auto_approve: false,
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 11: CreateGoal start → ask
// ---------------------------------------------------------------------------

pub struct GoalStartReviewAskPolicy;
impl PermissionPolicy for GoalStartReviewAskPolicy {
    fn name(&self) -> &str {
        "goal-start-review-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name == "CreateGoal"
            && let ToolInputDisplay::GoalStart { .. } = ctx.display
            && ctx.mode != PermissionMode::Auto
        {
            return PermissionPolicyResult::Ask {
                reason: Some("goal-start".into()),
                grant_dir: None,
                hint: None,
                deny_when_unattended: false,
                never_auto_approve: false,
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 12: plan-mode tools → approve
// ---------------------------------------------------------------------------

pub struct PlanModeToolApprovePolicy;
impl PermissionPolicy for PlanModeToolApprovePolicy {
    fn name(&self) -> &str {
        "plan-mode-tool-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name == "EnterPlanMode" || ctx.tool_name == "ExitPlanMode" {
            return PermissionPolicyResult::Approve {
                reason: Some("plan-mode-tool".into()),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 13: sensitive file → ask
// ---------------------------------------------------------------------------

pub struct SensitiveFileAccessAskPolicy;
impl PermissionPolicy for SensitiveFileAccessAskPolicy {
    fn name(&self) -> &str {
        "sensitive-file-access-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        for access in ctx.accesses {
            if access.kind == AccessKind::File
                && let Some(path) = &access.path
                && is_sensitive_file(path)
            {
                return PermissionPolicyResult::Ask {
                    reason: Some("sensitive-file".into()),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 14: git control path → ask
// ---------------------------------------------------------------------------

pub struct GitControlPathAccessAskPolicy;
impl PermissionPolicy for GitControlPathAccessAskPolicy {
    fn name(&self) -> &str {
        "git-control-path-access-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        for access in ctx.accesses {
            if access.kind == AccessKind::File
                && let Some(path) = &access.path
                && is_git_control_path(path)
            {
                return PermissionPolicyResult::Ask {
                    reason: Some("git-control-path".into()),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 15: yolo mode → approve
// ---------------------------------------------------------------------------

pub struct YoloModeApprovePolicy;
impl PermissionPolicy for YoloModeApprovePolicy {
    fn name(&self) -> &str {
        "yolo-mode-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.mode == PermissionMode::Yolo {
            return PermissionPolicyResult::Approve {
                reason: Some("yolo-mode".into()),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 16: swarm mode + AgentSwarm → ask
// ---------------------------------------------------------------------------

/// Require approval for the `AgentSwarm` tool while swarm mode is active.
///
/// Swarm batches can fan out to many agents and consume significant
/// resources, so they are not default-approved: the user is asked before a
/// swarm run starts.
///
/// Both spellings of the tool name are recognized: `AgentSwarm` (PascalCase,
/// used by the TypeScript agent-core) and `agent-swarm` (snake-case).
pub struct SwarmModeAgentSwarmApprovePolicy {
    swarm_mode: Option<Arc<Mutex<SwarmModeService>>>,
}

impl SwarmModeAgentSwarmApprovePolicy {
    /// Create the policy. Pass `None` when no swarm-mode state is available —
    /// the policy then always passes.
    pub fn new(swarm_mode: Option<Arc<Mutex<SwarmModeService>>>) -> Self {
        Self { swarm_mode }
    }
}

impl PermissionPolicy for SwarmModeAgentSwarmApprovePolicy {
    fn name(&self) -> &str {
        "swarm-mode-agent-swarm-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let Some(swarm_mode) = &self.swarm_mode else {
            return PermissionPolicyResult::Pass;
        };
        let swarm_mode = swarm_mode.lock().unwrap_or_else(|e| e.into_inner());
        if !swarm_mode.is_active() {
            return PermissionPolicyResult::Pass;
        }
        let tool_name = ctx.tool_name.to_ascii_lowercase();
        if tool_name == "agent-swarm" || tool_name == "agentswarm" {
            return PermissionPolicyResult::Ask {
                reason: Some("swarm-mode-agent-swarm".into()),
                grant_dir: None,
                hint: None,
                deny_when_unattended: false,
                never_auto_approve: false,
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 16: workspace boundary — outside-sandbox paths → ask / path: rules
// ---------------------------------------------------------------------------

/// The file and search tools whose explicit `path` argument falls under the
/// workspace sandbox boundary (plan D1 — the same six tools `classify_tool_path`
/// migrates).
const BOUNDARY_TOOLS: &[&str] = &[
    "Read",
    "Write",
    "StrReplace",
    "Edit",
    "Glob",
    "Grep",
    "ReadMediaFile",
];

/// The macOS TCC protected home-directory categories (US-BH11 / B-ADR-17):
/// touching any of these from a sandboxed process can trigger a system
/// authorization popup (TCC). Kept minimal and defensible — the three
/// categories every macOS install gates with a user-visible prompt on
/// first access by an unsandboxed-but-unentitled process. `~/Pictures`,
/// `~/Music`, `~/Movies` etc. are NOT listed: they stay behind the same
/// conservative unclassified-`~` ask rather than this (stronger) list.
pub const PROTECTED_HOME_CATEGORIES: &[&str] = &["Desktop", "Documents", "Downloads"];

/// Windows protected system categories (US-PG2 / PG-ADR-8): touching these
/// can trigger a UAC elevation prompt, the Windows counterpart of the
/// macOS TCC story. Matched as folded absolute prefixes with a wildcard
/// drive segment (`?`), so the table itself stays platform-neutral and
/// cross-platform testable.
pub const PROTECTED_SYSTEM_CATEGORIES: &[&str] = &[
    "?/windows/system32",
    "?/program files",
    "?/program files (x86)",
];

/// The user-facing ask reason when a command touches a protected
/// home directory (English, matching the sentence-form reasons of the
/// sibling policies in this file).
pub const PROTECTED_DIR_ASK_REASON: &str = "the command touches a system-protected home directory (this may trigger a system authorization prompt)";

/// The user-facing ask reason when a `~`-rooted target cannot be
/// statically classified as protected or not.
pub const UNCLASSIFIED_HOME_ASK_REASON: &str =
    "the home-directory target cannot be statically classified";

/// The Bash execution-directory review (US-BH10, layers 2+3): the explicit
/// `cwd` argument and every statically known `cd`-style target in the command
/// are classified against the sandbox like file-tool paths. Any `Outside`
/// directory asks, carrying the canonical directory as `grant_dir` so the
/// existing grant pipeline applies. An `Escape` shape (a relative `..` chain
/// pushed out of the sandbox) also asks, but without a `grant_dir`: unlike
/// the file tools there is no Bash tool-layer cwd validation to refuse it
/// ([`WorkspaceBoundaryPolicy`] lets Escape through on the same assumption),
/// so the permission chain is the only line of defense — and a relative
/// escape has no canonical outside path to grant anyway. The tool's default
/// `cwd` never takes part (only model-supplied values are reviewed). Sits
/// before
/// [`SessionApprovalHistoryPolicy`] and the ask/allow rule policies: the
/// directory review must precede any approval-based auto-grant, so a
/// previously approved command re-run with an outside directory still asks
/// (it still precedes [`WorkspaceBoundaryPolicy`] transitively). Segments
/// with substitutions (`Unparsed`) are not reviewed as directories — their
/// targets are statically unresolvable, so they stay ordinary command
/// segments for rule matching (conservative).
///
/// US-BH11 (B-ADR-17): with `os_home` wired, `~`-prefixed candidates are no
/// longer silently skipped. They expand against the OS user home and are
/// classified — the sandbox verdict first (a granted category directory is
/// `Inside` and must not re-ask), then the protected home categories. A
/// protected category (`~/Desktop`, `~/Documents`, `~/Downloads` and their
/// home-absolute expanded forms, case-insensitive — see
/// [`PROTECTED_HOME_CATEGORIES`]) asks with the protected-dir reason and
/// the category directory as `grant_dir` (one grant covers the whole
/// category); every other `~`-rooted target (including bare `~`) asks
/// conservatively, carrying the expanded target as `grant_dir` so the
/// same grant pipeline applies (one session grant ends the re-asking). The
/// whole command text is also scanned for protected patterns as plain
/// arguments (`cp a ~/Desktop/b`), matched as full path segments to avoid
/// prose false positives. With `os_home` unwired (`None`, legacy hosts) the
/// `~` candidates keep the legacy silent skip.
pub struct BashExecutionDirectoryAskPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
    os_home: Option<Arc<PathBuf>>,
}

impl BashExecutionDirectoryAskPolicy {
    pub fn new(
        workspace_paths: Option<Arc<WorkspacePaths>>,
        os_home: Option<Arc<PathBuf>>,
    ) -> Self {
        Self {
            workspace_paths,
            os_home,
        }
    }
}

/// Fold a path spelling for matching: lowercase ASCII, `\` → `/`, and the
/// MSYS drive form (`/c/x` → `c:/x`). Pure string work — deliberately not
/// `normalize_for_comparison` (which only folds the drive letter and the
/// verbatim prefix, and is Windows-gated at the semantic layer).
pub(crate) fn fold_path_spelling(text: &str) -> String {
    let mut s: String = text
        .chars()
        .map(|c| if c == '\\' { '/' } else { c })
        .collect();
    // MSYS drive form: "/c/..." -> "c:/...".
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/' {
        s = format!("{}:/{}", (bytes[1] as char).to_ascii_lowercase(), &s[3..]);
    }
    s.to_ascii_lowercase()
}

/// The folded home spelling a folded path is anchored against: a drive-less
/// path (`/users/me/desktop`) is compared against the home's form with its
/// drive stripped (`c:/users/me` → `/users/me`), while a path carrying a
/// drive must match the home's drive (US-PG2 b1 — the anchor-drive mirror).
fn folded_home_anchor<'a>(folded_home: &'a str, folded_path: &str) -> &'a str {
    if !folded_path.starts_with('/') {
        return folded_home;
    }
    let bytes = folded_home.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &folded_home[2..]
    } else {
        folded_home
    }
}

/// String-level scan for Windows protected system categories: every
/// quote-aware shell token is folded and matched against the
/// wildcard-drive prefixes. Returns `(expanded token, category)` — the
/// matched token as the touched target and the folded category form
/// (e.g. `c:/windows/system32`) as the grant target. The fold is pure
/// string work: nothing is mapped to any platform spelling, and the
/// grant records this folded form itself.
fn protected_system_hit_in_text(command: &str) -> Option<(PathBuf, PathBuf)> {
    use super::command_facet::shell_tokens;
    // Quote-aware tokenization: a spaced category (`Program Files`) is a
    // single token only when the shell spelling quotes it.
    for token in shell_tokens(command) {
        if token.is_empty() {
            continue;
        }
        let folded = fold_path_spelling(&token);
        // The wildcard `?` stands for the drive segment of a folded
        // absolute form ("c:/windows/system32") — a drive-less or
        // non-drive first segment never matches.
        let Some((drive, tail)) = folded.split_once('/') else {
            continue;
        };
        if !drive.ends_with(':') {
            continue;
        }
        for category in PROTECTED_SYSTEM_CATEGORIES {
            // Strip the "?/" wildcard prefix; an entry without it is a
            // table bug — skip it rather than silently truncating.
            let Some(expected) = category.strip_prefix("?/") else {
                continue;
            };
            // Segment-boundary match: the category itself or a path under
            // it, never a longer sibling segment ("system32x").
            if tail == expected || tail.starts_with(&format!("{expected}/")) {
                return Some((
                    PathBuf::from(token),
                    PathBuf::from(format!("{drive}/{expected}")),
                ));
            }
        }
    }
    None
}

impl BashExecutionDirectoryAskPolicy {
    /// Expand a `~`-rooted target against the wired OS home. `None` when
    /// `os_home` is unwired (the legacy skip) or the text is not
    /// `~`-rooted. Bare `~` expands to the home itself.
    fn expand_home_rooted(&self, text: &str) -> Option<PathBuf> {
        let home = self.os_home.as_deref()?;
        let rest = text.strip_prefix('~')?;
        Some(if rest.is_empty() {
            home.to_path_buf()
        } else {
            home.join(rest.strip_prefix('/').unwrap_or(rest))
        })
    }

    /// The folded canonical spelling of each protected category's resolved
    /// location, paired with the category dir in canonical spelling — the
    /// shared Route 3 input. Computed once per command-text scan (up to 3
    /// `canonicalize()` calls per scan, never per token).
    fn folded_canonical_categories(&self) -> Vec<(String, PathBuf)> {
        let Some(home) = self.os_home.as_deref() else {
            return Vec::new();
        };
        PROTECTED_HOME_CATEGORIES
            .iter()
            .filter_map(|category| {
                let dir = home.join(category);
                let canonical = dir.canonicalize().ok()?; // zero-io-allow: baseline Path IO, see F-T13-2
                Some((fold_path_spelling(&canonical.to_string_lossy()), dir))
            })
            .collect()
    }

    /// Resolve the protected category for a home-anchored path. Three
    /// routes: structural compare (exact spelling), folded compare
    /// (equivalent spellings, drive-less forms included), and the
    /// category's resolved form (cloud redirection, matched against the
    /// precomputed `canonical_categories` — see
    /// [`Self::folded_canonical_categories`]). Returns the category dir in
    /// canonical spelling — the grant target must not depend on the casing
    /// the command used.
    fn resolve_protected_category(
        &self,
        path: &Path,
        canonical_categories: &[(String, PathBuf)],
    ) -> Option<PathBuf> {
        let home = self.os_home.as_deref()?;
        // Route 1: structural, exact spelling.
        if let Ok(rest) = path.strip_prefix(home)
            && let Some(head) = rest.components().next()
        {
            let head = head.as_os_str().to_string_lossy();
            if let Some(category) = PROTECTED_HOME_CATEGORIES
                .iter()
                .find(|category| head.eq_ignore_ascii_case(category))
            {
                return Some(home.join(category));
            }
        }
        // Route 2: folded compare for equivalent spellings. A drive-less
        // spelling is compared against the home's form with its drive
        // stripped; a spelling carrying a drive must match the home's
        // drive (US-PG2 b1 anchor-drive mirror).
        let folded_path = fold_path_spelling(&path.to_string_lossy());
        let folded_home = fold_path_spelling(&home.to_string_lossy());
        let anchor = folded_home_anchor(&folded_home, &folded_path);
        if let Some(rest) = folded_path.strip_prefix(&format!("{anchor}/")) {
            let head = rest.split('/').next()?;
            if let Some(category) = PROTECTED_HOME_CATEGORIES
                .iter()
                .find(|category| head.eq_ignore_ascii_case(category))
            {
                return Some(home.join(category));
            }
        }
        // Route 3: the category's resolved (redirected) location.
        for (folded_canonical, dir) in canonical_categories {
            if folded_path == *folded_canonical
                || folded_path.starts_with(&format!("{folded_canonical}/"))
            {
                return Some(dir.clone());
            }
        }
        None
    }

    /// [`Self::resolve_protected_category`] for callers without a
    /// precomputed Route 3 input — computes the folded canonical category
    /// forms itself (up to 3 `canonicalize()` calls).
    fn protected_category_of(&self, path: &Path) -> Option<PathBuf> {
        let canonical_categories = self.folded_canonical_categories();
        self.resolve_protected_category(path, &canonical_categories)
    }

    /// String-level scan of the whole command text for protected patterns
    /// as plain arguments (`cp a ~/Desktop/b`): the `~`-form, any
    /// home-anchored equivalent spelling (folded compare, drive-less forms
    /// included), and a plain spelling of a category's resolved
    /// (redirected) location. When the home-category scan misses, a second
    /// pass matches Windows system categories
    /// ([`protected_system_hit_in_text`]). Only full path segments count —
    /// a bare "Desktop" substring in prose must not hit. Returns `(PathBuf,
    /// PathBuf)`: the expanded token and the category dir as grant target.
    fn protected_hit_in_command_text(&self, command: &str) -> Option<(PathBuf, PathBuf)> {
        let home = self.os_home.as_deref()?;
        let folded_home = fold_path_spelling(&home.to_string_lossy());
        // Route 3's resolved forms, computed once per scan (up to 3
        // `canonicalize()` calls, never per token) — the entry filter needs
        // them to let a redirected spelling through (US-PG2 b3).
        let canonical_categories = self.folded_canonical_categories();
        for token in command.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`')) {
            if token.is_empty() || token == "~" {
                continue; // bare `~` folds into the candidate-loop arm
            }
            let expanded = if let Some(rest) = token.strip_prefix("~/") {
                home.join(rest)
            } else {
                let folded_token = fold_path_spelling(token);
                let anchor = folded_home_anchor(&folded_home, &folded_token);
                let home_anchored = folded_token.starts_with(&format!("{anchor}/"));
                // A plain spelling of a category's resolved (redirected)
                // location is let through too — it resolves through
                // Route 3. Segment-boundary prefix match only: `x/y`
                // matches `x/y` or `x/y/...`, never `x/y2`.
                let resolved_spelling = canonical_categories.iter().any(|(folded_canonical, _)| {
                    folded_token == *folded_canonical
                        || folded_token.starts_with(&format!("{folded_canonical}/"))
                });
                if !home_anchored && !resolved_spelling {
                    continue;
                }
                PathBuf::from(token)
            };
            if let Some(category) =
                self.resolve_protected_category(&expanded, &canonical_categories)
            {
                return Some((expanded, category));
            }
        }
        // Windows system categories (US-PG2 b2): second pass when the
        // home-category scan missed — a wildcard-drive absolute prefix
        // match carrying the same (expanded token, category) shape, with
        // the folded category as the grant target.
        protected_system_hit_in_text(command)
    }
}

impl PermissionPolicy for BashExecutionDirectoryAskPolicy {
    fn name(&self) -> &str {
        "bash-execution-directory"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        use super::command_facet::{
            CommandSegment, extract_directory_switch, split_command_segments,
        };
        let Some(workspace_paths) = &self.workspace_paths else {
            return PermissionPolicyResult::Pass;
        };
        if ctx.tool_name != "Bash" {
            return PermissionPolicyResult::Pass;
        }
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(cwd) = ctx.args.get("cwd").and_then(|v| v.as_str())
            && !cwd.is_empty()
        {
            candidates.push(PathBuf::from(cwd));
        }
        if let Some(command) = ctx.command_text {
            for segment in split_command_segments(command) {
                if let CommandSegment::Resolved(text) = segment
                    && let Some(target) = extract_directory_switch(&text)
                {
                    candidates.push(target);
                }
            }
        }
        for candidate in candidates {
            // US-BH11 (B-ADR-17): `~`-prefixed targets are expanded against
            // the wired OS home and classified — first against the sandbox
            // (a granted category directory is `Inside` and must not
            // re-ask), then against the protected home categories. A
            // protected hit asks with the category directory as grant_dir
            // (one grant covers the whole category); every other
            // home-rooted target (incl. bare `~`) asks conservatively,
            // carrying the expanded target as grant_dir so the same grant
            // pipeline applies. Unwired (`None`, legacy hosts) keeps the
            // historical skip: the segment stays in the rule match string
            // (see `command_rule_matcher`) and is never covered by a
            // narrow allow rule for the trailing command.
            let candidate_text = candidate.to_string_lossy();
            if candidate_text.starts_with('~') {
                let Some(expanded) = self.expand_home_rooted(&candidate_text) else {
                    continue; // os_home unwired — the legacy silent skip
                };
                match workspace_paths.classify(&expanded) {
                    PathClassification::Inside(_) => continue,
                    PathClassification::Escape { .. } | PathClassification::Outside(_) => {
                        if let Some(category) = self.protected_category_of(&expanded) {
                            return PermissionPolicyResult::Ask {
                                reason: Some(PROTECTED_DIR_ASK_REASON.into()),
                                grant_dir: Some(category),
                                hint: Some(protected_area_hint(PROTECTED_DIR_ASK_REASON)),
                                deny_when_unattended: false,
                                never_auto_approve: false,
                            };
                        }
                        return PermissionPolicyResult::Ask {
                            reason: Some(UNCLASSIFIED_HOME_ASK_REASON.into()),
                            grant_dir: Some(expanded),
                            hint: None,
                            deny_when_unattended: false,
                            never_auto_approve: false,
                        };
                    }
                }
            }
            // A home-absolute expanded form written out explicitly
            // (`cd /Users/<name>/Desktop`) — the path sits outside the
            // sandbox either way, but when it names a protected home
            // category the protected-dir reason is the honest one for the
            // user (`protected_category_of` returns `None` when `os_home`
            // is unwired, keeping the legacy verdicts untouched).
            let protected_category = self.protected_category_of(&candidate);
            match workspace_paths.classify(&candidate) {
                PathClassification::Outside(canonical) => {
                    if let Some(category) = protected_category {
                        return PermissionPolicyResult::Ask {
                            reason: Some(PROTECTED_DIR_ASK_REASON.into()),
                            grant_dir: Some(category),
                            hint: Some(protected_area_hint(PROTECTED_DIR_ASK_REASON)),
                            deny_when_unattended: false,
                            never_auto_approve: false,
                        };
                    }
                    return PermissionPolicyResult::Ask {
                        reason: Some(
                            "the execution directory is outside the workspace sandbox".into(),
                        ),
                        grant_dir: Some(canonical),
                        hint: None,
                        deny_when_unattended: false,
                        never_auto_approve: false,
                    };
                }
                // A relative `..` escape has no canonical outside path to
                // grant, and the Bash tool layer performs no cwd validation
                // of its own — the ask is the only review it ever gets.
                PathClassification::Escape { .. } => {
                    return PermissionPolicyResult::Ask {
                        reason: Some(
                            "the execution directory escapes the workspace sandbox".into(),
                        ),
                        grant_dir: None,
                        hint: None,
                        deny_when_unattended: false,
                        never_auto_approve: false,
                    };
                }
                PathClassification::Inside(_) => {}
            }
        }
        // US-BH11: the command text is also scanned as a whole — a
        // protected home directory appearing as a plain argument (`cp a
        // ~/Desktop/b`) or a Windows system category (`cp a
        // C:\Windows\System32\x`) must hit, not only cwd/cd segments. The
        // scan only counts full path segments (see
        // `protected_hit_in_command_text`) so prose mentions of "Desktop"
        // never hit. A hit inside the sandbox (a granted category) does
        // not ask.
        if let Some(command) = ctx.command_text
            && let Some((expanded, category)) = self.protected_hit_in_command_text(command)
            && !matches!(
                workspace_paths.classify(&expanded),
                PathClassification::Inside(_)
            )
        {
            return PermissionPolicyResult::Ask {
                reason: Some(PROTECTED_DIR_ASK_REASON.into()),
                grant_dir: Some(category),
                hint: Some(protected_area_hint(PROTECTED_DIR_ASK_REASON)),
                deny_when_unattended: false,
                never_auto_approve: false,
            };
        }
        PermissionPolicyResult::Pass
    }
}

/// Route clean outside-sandbox paths through the permission chain.
///
/// The file/search tools (Task 1) no longer refuse an outside absolute path
/// themselves — the request reaches the chain and this policy decides where
/// it sits relative to the session sandbox (plan D2).
///
/// Evaluation:
/// - `services.workspace_paths` not wired → Pass (legacy hosts keep their
///   pre-policy behavior).
/// - Non-boundary tool, or no non-empty string `args["path"]` → Pass.
///   `extract_file_accesses` is deliberately untouched, so
///   `SensitiveFileAccessAskPolicy` / `GitControlPathAccessAskPolicy` keep
///   their existing Glob/Grep behavior.
/// - [`WorkspacePaths::classify`] → `Inside` / `Escape` → Pass (Inside falls
///   to the regular policies; Escape is already refused at the tool layer).
/// - `Outside(canonical)` → the first `path:` rule whose glob matches the
///   canonical path wins: deny → deny, allow → approve, ask → ask with the
///   rule reason. No matching rule → ask with the outside reason. Both asks
///   carry the `grant_dir` Task 3 turns into once/session/persist directory
///   grants (the canonical path itself for search roots, its parent for file
///   targets).
///
/// The mode split needs no code here: `AutoModeApprovePolicy` (chain
/// position 5) and `YoloModeApprovePolicy` (chain position 14) sit ahead, so
/// this policy effectively only fires in Manual mode — the mode semantics are
/// the user contract (pinned by chain tests in `permission/mod.rs`).
pub struct WorkspaceBoundaryPolicy {
    workspace_paths: Option<Arc<WorkspacePaths>>,
}

impl WorkspaceBoundaryPolicy {
    /// Create the policy. Pass `None` when no sandbox is wired — the policy
    /// then always passes.
    pub fn new(workspace_paths: Option<Arc<WorkspacePaths>>) -> Self {
        Self { workspace_paths }
    }
}

impl PermissionPolicy for WorkspaceBoundaryPolicy {
    fn name(&self) -> &str {
        "workspace-boundary"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        let Some(workspace_paths) = &self.workspace_paths else {
            return PermissionPolicyResult::Pass;
        };
        if !BOUNDARY_TOOLS.contains(&ctx.tool_name) {
            return PermissionPolicyResult::Pass;
        }
        // Read's canonical shape is top-level `path` (legacy `reads[]` may
        // still appear); Write /
        // Edit / Glob / Grep / ReadMediaFile keep the top-level `path`.
        // Collect the candidate paths from whichever shape the args carry,
        // then adjudicate the first outside one — a missed shape here makes
        // the boundary gate silently Pass (the regression the batch-read
        // shape introduced).
        let mut candidate_paths: Vec<&str> = Vec::new();
        if let Some(reads) = ctx.args.get("reads").and_then(|value| value.as_array()) {
            for entry in reads {
                if let Some(path) = entry.get("path").and_then(|value| value.as_str()) {
                    candidate_paths.push(path);
                }
            }
        } else if let Some(path_arg) = ctx.args.get("path").and_then(|value| value.as_str()) {
            candidate_paths.push(path_arg);
        }
        if candidate_paths.is_empty() {
            return PermissionPolicyResult::Pass;
        }

        for path_arg in candidate_paths {
            if path_arg.is_empty() {
                continue;
            }
            let PathClassification::Outside(canonical) =
                workspace_paths.classify(Path::new(path_arg))
            else {
                // Inside → the regular policies decide (session approvals,
                // default-approve, ...); Escape → refused at the tool layer
                // before the chain ever runs.
                continue;
            };

            // `path:` rules, first match wins. Only rules carrying the `path:`
            // prefix are interpreted here — the tool-name DSL
            // (`match_permission_rule`) is a dead end and stays untouched (plan
            // D2). A malformed glob never matches (the rule is skipped).
            let matched = ctx.rules.iter().find(|rule| {
                let Some(suffix) = rule.pattern.strip_prefix("path:") else {
                    return false;
                };
                Glob::new(suffix)
                    .map(|glob| glob.compile_matcher().is_match(&canonical))
                    .unwrap_or(false)
            });

            let grant_dir = grant_dir_for(ctx.tool_name, &canonical);
            return match matched {
                Some(rule) if rule.decision == RuleDecision::Deny => PermissionPolicyResult::Deny {
                    reason: Some("outside-sandbox path rule".into()),
                    // Plan D4: every outside-sandbox denial carries the
                    // NEVER-bypass contract — the model must not route around
                    // the declined rule through other tools or spellings.
                    message: Some(format!(
                        "access to paths matching '{}' is denied by rule. \
                         {OUTSIDE_SANDBOX_DENIAL_CONTRACT}",
                        rule.pattern
                    )),
                },
                Some(rule) if rule.decision == RuleDecision::Allow => {
                    PermissionPolicyResult::Approve {
                        reason: Some("outside-sandbox path rule".into()),
                    }
                }
                Some(_) => PermissionPolicyResult::Ask {
                    reason: Some("outside-sandbox path rule".into()),
                    grant_dir: Some(grant_dir),
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                },
                None => PermissionPolicyResult::Ask {
                    reason: Some("the path is outside the workspace sandbox".into()),
                    grant_dir: Some(grant_dir),
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                },
            };
        }
        PermissionPolicyResult::Pass
    }
}

/// The directory a positive approval would authorize (no I/O, by tool
/// category): the canonical path itself when it is a search root (Glob/Grep
/// take a directory argument), otherwise its parent — a file target never
/// grants the file, always the enclosing directory. A canonical path with no
/// parent (`/`) degenerates to itself.
fn grant_dir_for(tool_name: &str, canonical: &Path) -> PathBuf {
    if matches!(tool_name, "Glob" | "Grep") {
        return canonical.to_path_buf();
    }
    canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| canonical.to_path_buf())
}

// ---------------------------------------------------------------------------
// Policy 17: default-approve tools → approve
// ---------------------------------------------------------------------------

pub struct DefaultToolApprovePolicy;
impl PermissionPolicy for DefaultToolApprovePolicy {
    fn name(&self) -> &str {
        "default-tool-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if DEFAULT_APPROVE_TOOLS.contains(&ctx.tool_name) {
            return PermissionPolicyResult::Approve {
                reason: Some("default-approve".into()),
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 18: git cwd write → ask
// ---------------------------------------------------------------------------

/// Ask for approval when a tool call writes into the `.git` control
/// directory.
///
/// Writes inside `.git/` (objects, refs, hooks, config) mutate repository
/// internals and can corrupt or overwrite VCS state, so they require
/// explicit user approval. Read accesses are deliberately not gated here —
/// they are handled by [`GitControlPathAccessAskPolicy`].
///
/// Note: `is_git_control_path` matches any path component named `.git`,
/// which also covers `path.contains(".git/")` and paths that end in `.git`.
pub struct GitCwdWriteApprovePolicy;

impl PermissionPolicy for GitCwdWriteApprovePolicy {
    fn name(&self) -> &str {
        "git-cwd-write-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        for access in ctx.accesses {
            let writes = matches!(
                access.operation,
                AccessOperation::Write | AccessOperation::ReadWrite
            );
            if !writes {
                continue;
            }
            if let Some(path) = &access.path
                && is_git_control_path(path)
            {
                return PermissionPolicyResult::Ask {
                    reason: Some("git-cwd-write".into()),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                };
            }
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 19: fallback → ask
// ---------------------------------------------------------------------------

/// `CreateScheduledTask` never auto-approves in ANY mode (C2 / stage-2
/// B1 / ADR-013 e / review M1's production wiring): the workspace-task
/// creation is the agent-raised, human-judged channel — the approval ask
/// it raises carries `never_auto_approve: true`, so no mode policy
/// (Auto/Yolo), no session-approval memory, no default-approve list, and
/// no headless translation may resolve it to `Approved`. Sits FIRST in
/// the chain (before every auto-approve policy) so the decision is
/// structural, not mode-dependent: the outcome is always a presented
/// ask (a connected human answers) or a rejection (nobody can).
pub struct CreateScheduledTaskNeverAutoApprovePolicy;
impl PermissionPolicy for CreateScheduledTaskNeverAutoApprovePolicy {
    fn name(&self) -> &str {
        "create-scheduled-task-never-auto-approve"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name == "CreateScheduledTask" {
            return PermissionPolicyResult::Ask {
                reason: Some("workspace scheduled task creation requires user approval".into()),
                grant_dir: None,
                hint: None,
                deny_when_unattended: false,
                never_auto_approve: true,
            };
        }
        PermissionPolicyResult::Pass
    }
}

// ---------------------------------------------------------------------------
// Policy 20: RequestDirectoryGrant → the directory-grant application ask
// ---------------------------------------------------------------------------

/// `RequestDirectoryGrant` (M1 command fence, ADR-002): the model's
/// application for a fence widening is itself an ask — the chain head
/// turns every call of the tool into the grant ask the existing approval
/// pipeline understands.
///
/// - `Manual` / `Yolo` → `Ask { grant_dir: <applied directory> }`: the
///   approval card lands on the session's approval gate, and an approval
///   with `session` / `persist` scope flows through `approval.decide` to
///   `apply_grant` (the directory grant). `never_auto_approve: false` —
///   unlike the cron creation, a grant is the adjudicated memory and its
///   scope semantics are the ordinary once/session/persist ones.
/// - `Auto` → `Deny` with the closed-channel message: auto mode has no
///   approval card to land the application on (ADR-002's registered-always
///   deviation — registration is a static set, so the policy carries the
///   mode gate the ADR originally put on registration).
///
/// The policy answers only for this tool name, before the mode approvals:
/// in yolo mode it runs ahead of `YoloModeApprovePolicy` (the application
/// must still reach a human) and in manual mode ahead of every
/// approval-memory / default-approve arm (a remembered "always allow" for
/// the bare tool name must never hand out a NEW directory — the grant
/// itself is the memory).
///
/// The ask carries NO parameter facet: `approval_rule` is the bare tool
/// name, and the ask path never memorizes a grant-carrying ask as a
/// session rule (`turn_flow::hooks`' plan-D3 rule), so no "always allow"
/// card response can pre-approve future applications.
pub struct RequestDirectoryGrantAskPolicy;
impl PermissionPolicy for RequestDirectoryGrantAskPolicy {
    fn name(&self) -> &str {
        "request-directory-grant-ask"
    }
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        if ctx.tool_name != crate::tools::request_directory_grant::REQUEST_DIRECTORY_GRANT_TOOL_NAME
        {
            return PermissionPolicyResult::Pass;
        }
        match ctx.mode {
            PermissionMode::Auto => PermissionPolicyResult::Deny {
                reason: Some("request-directory-grant:auto-mode".into()),
                message: Some(
                    crate::tools::request_directory_grant::AUTO_MODE_CHANNEL_CLOSED_MESSAGE.into(),
                ),
            },
            PermissionMode::Manual | PermissionMode::Yolo => {
                // The tool's own validation is authoritative: a malformed
                // application (relative / blank) gets no grant card — the
                // tool refuses it with the actionable message.
                let Ok(application) =
                    crate::tools::request_directory_grant::parse_application(ctx.args)
                else {
                    return PermissionPolicyResult::Pass;
                };
                PermissionPolicyResult::Ask {
                    reason: Some(application.justification),
                    grant_dir: Some(application.path),
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: false,
                }
            }
        }
    }
}

pub struct FallbackAskPolicy;
impl PermissionPolicy for FallbackAskPolicy {
    fn name(&self) -> &str {
        "fallback-ask"
    }
    fn evaluate(&self, _ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        PermissionPolicyResult::Ask {
            reason: Some("fallback".into()),
            grant_dir: None,
            hint: None,
            deny_when_unattended: false,
            never_auto_approve: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use crate::cancel::CancelToken;
    use crate::session::approval_payload::{ApprovalHint, NonEmptyString};
    use crate::swarm::SwarmModeTrigger;
    use crate::tool::ToolAccess;

    use super::*;

    // ------------------------------------------------------------------
    // Sensitive-file / git-control screening (separator agnosticism)
    // ------------------------------------------------------------------

    /// A Windows-spelled path must be screened the same way a POSIX one is.
    ///
    /// The regression this pins: the string forms of these checks split on
    /// `/` only, so on Windows the basename became the whole path and the
    /// `.git` component test never fired. The practical consequence was not
    /// cosmetic — the sensitive gate silently stopped matching, so an
    /// outside `.env` read fell through to YOLO's blanket approval.
    #[test]
    fn should_screen_sensitive_files_written_with_windows_separators() {
        // Then .env is sensitive however the path is spelled
        assert!(is_sensitive_file(r"C:\Users\me\proj\.env"));
        assert!(is_sensitive_file(r"C:\Users\me\proj\.env.production"));
        assert!(
            !is_sensitive_file(r"C:\Users\me\proj\.env.example"),
            "the example variant stays surfaceable"
        );

        // And the key material and credential stores
        assert!(is_sensitive_file(r"C:\Users\me\.ssh\id_rsa"));
        assert!(
            !is_sensitive_file(r"C:\Users\me\.ssh\id_rsa.pub"),
            "public keys are not sensitive"
        );
        assert!(is_sensitive_file(r"C:\Users\me\.aws\credentials"));
        assert!(is_sensitive_file(r"C:\Users\me\proj\credentials.json"));

        // And an ordinary file is still ordinary
        assert!(!is_sensitive_file(r"C:\Users\me\proj\src\main.rs"));
    }

    /// The `.aws` / `.gcp` credential check is a COMPONENT pair, so a
    /// filename that merely contains the substring does not hit it.
    #[test]
    fn should_match_the_aws_credentials_pair_on_components_only() {
        assert!(is_sensitive_file(r"C:\Users\me\.aws\credentials"));
        assert!(is_sensitive_file("/Users/me/.gcp/credentials"));
        assert!(
            is_sensitive_file(r"C:\Users\me\.aws\credentials.json"),
            "a filename under the .aws component is still a credential store"
        );
        assert!(
            !is_sensitive_file(r"C:\Users\me\my.aws\notes.txt"),
            "a directory merely named like .aws is not the credential store"
        );
    }

    /// A `.git` control path must be recognized with either separator.
    #[test]
    fn should_recognize_git_control_paths_with_either_separator() {
        assert!(is_git_control_path(r"C:\Users\me\proj\.git\config"));
        assert!(is_git_control_path("/Users/me/proj/.git/config"));
        assert!(
            !is_git_control_path(r"C:\Users\me\proj\github.com\config"),
            "a non-component match does not count"
        );
    }

    // ------------------------------------------------------------------
    // AgentCronBudgetGatePolicy (stage-1 batch-1, S8 / SDR-006)
    // ------------------------------------------------------------------

    /// Owned gate-test bundle (the context borrows only within the owning
    /// scope).
    struct GateBundle {
        args: serde_json::Value,
        display: ToolInputDisplay,
        cancel: CancelToken,
        approvals: HashSet<String>,
    }

    fn gate_bundle() -> GateBundle {
        GateBundle {
            args: serde_json::json!({ "cron": "* * * * *", "recurring": true }),
            display: ToolInputDisplay::Generic {
                summary: crate::session::approval_payload::NonEmptyString::new("cron")
                    .expect("literal summary is non-empty"),
            },
            cancel: CancelToken::new(),
            approvals: HashSet::new(),
        }
    }

    fn gate_ctx(
        bundle: &GateBundle,
        mode: PermissionMode,
        turn_origin: crate::permission::TurnOriginContext,
    ) -> PermissionPolicyContext<'_> {
        PermissionPolicyContext {
            tool_name: "SetTimer",
            tool_call_id: "gate-call",
            args: &bundle.args,
            approval_rule: "SetTimer",
            display: &bundle.display,
            accesses: &[],
            mode,
            rules: &[],
            session_approvals: &bundle.approvals,
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin,
            command_text: None,
        }
    }

    #[test]
    fn should_pass_every_set_timer_call_through_the_gate_in_every_posture() {
        // C1: SetTimer's schema is delay+message only — the call IS a
        // one-shot with budget 1 by construction, so the gate passes it
        // in every mode and turn origin (the model's legitimate
        // self-timing home turf).
        let interactive = crate::permission::TurnOriginContext::Interactive;
        let unattended_cron = crate::permission::TurnOriginContext::Cron {
            workspace: true,
            reject_asks: true,
            readonly: false,
            task_id: "cron-g".to_string(),
        };
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            for origin in [&interactive, &unattended_cron] {
                let mut bundle = gate_bundle();
                // The SetTimer args carry neither recurring nor
                // max_fires.
                bundle.args.as_object_mut().unwrap().remove("recurring");
                bundle.args.as_object_mut().unwrap().remove("max_fires");
                let ctx = gate_ctx(&bundle, mode, (*origin).clone());
                assert!(
                    matches!(
                        AgentCronBudgetGatePolicy.evaluate(&ctx),
                        PermissionPolicyResult::Pass
                    ),
                    "SetTimer passes the gate: mode={mode:?} origin={origin:?}"
                );
            }
        }
    }

    #[test]
    fn should_still_deny_a_declared_recurring_budget_shape_on_the_gate() {
        // The mechanical guard (kept for callers that still send the
        // legacy shape — e.g. a future budget-bearing timer): a declared
        // recurring budget over the gate still asks an answerable
        // posture and denies Auto, exactly as before. The legacy shape
        // cannot be produced by SetTimer's schema; this pins the gate's
        // arithmetic, not a product face.
        let mut bundle = gate_bundle();
        bundle.args["recurring"] = serde_json::json!(true);
        bundle.args.as_object_mut().unwrap().remove("max_fires");
        let interactive = crate::permission::TurnOriginContext::Interactive;
        let ctx = gate_ctx(&bundle, PermissionMode::Manual, interactive.clone());
        assert!(matches!(
            AgentCronBudgetGatePolicy.evaluate(&ctx),
            PermissionPolicyResult::Ask { .. }
        ));
        let ctx = gate_ctx(&bundle, PermissionMode::Auto, interactive);
        assert!(matches!(
            AgentCronBudgetGatePolicy.evaluate(&ctx),
            PermissionPolicyResult::Deny { .. }
        ));
    }

    #[test]
    fn should_deny_a_one_shot_with_a_declared_budget_before_any_approval() {
        // m3: `recurring=false` + a declared `max_fires` is a caller bug
        // (`add`'s validation rejects it) — the gate denies it up front so
        // a Manual user never approves a doomed call. Interactive turns
        // included: the shape is invalid regardless of lineage.
        let mut bundle = gate_bundle();
        bundle.args["recurring"] = serde_json::json!(false);
        bundle.args["max_fires"] = serde_json::json!(2);
        let ctx = gate_ctx(
            &bundle,
            PermissionMode::Manual,
            crate::permission::TurnOriginContext::Interactive,
        );
        match AgentCronBudgetGatePolicy.evaluate(&ctx) {
            PermissionPolicyResult::Deny { message, .. } => {
                let message = message.expect("denial carries a message");
                assert!(
                    message.contains("一次性任务无此参数"),
                    "the one-shot-with-budget receipt: {message}"
                );
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn should_pass_when_a_cron_lineage_turn_creates_a_one_shot_task() {
        // The A.6a cross cell: a cron-fired turn creating a ONE-SHOT passes
        // the gate (budget 1) — the lineage defense (S9) is a separate
        // check, not the budget gate's business.
        let mut bundle = gate_bundle();
        bundle.args["recurring"] = serde_json::json!(false);
        bundle.args.as_object_mut().unwrap().remove("max_fires");
        let ctx = gate_ctx(
            &bundle,
            PermissionMode::Manual,
            crate::permission::TurnOriginContext::Cron {
                workspace: true,
                reject_asks: true,
                readonly: false,
                task_id: "cron-l1".to_string(),
            },
        );

        assert!(matches!(
            AgentCronBudgetGatePolicy.evaluate(&ctx),
            PermissionPolicyResult::Pass
        ));
    }

    #[test]
    fn should_pass_when_the_tool_is_not_cron_create() {
        // A non-SetTimer tool never hits the gate.
        let args = serde_json::json!({ "command": "ls" });
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("ls")
                .expect("literal summary is non-empty"),
        };
        let cancel = CancelToken::new();
        let ctx = PermissionPolicyContext {
            tool_name: "Bash",
            tool_call_id: "gate-call",
            args: &args,
            approval_rule: "Bash",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: crate::permission::TurnOriginContext::Interactive,
            command_text: None,
        };

        assert!(matches!(
            AgentCronBudgetGatePolicy.evaluate(&ctx),
            PermissionPolicyResult::Pass
        ));
    }

    #[test]
    fn should_carry_the_three_receipt_elements_when_denying_over_gate() {
        // The denial receipt names the gate value, says retrying at this
        // posture cannot reach a higher budget, and offers the reroute
        // paths (spec A.2a / D-M8).
        let bundle = gate_bundle();
        let ctx = gate_ctx(
            &bundle,
            PermissionMode::Auto,
            crate::permission::TurnOriginContext::Interactive,
        );

        match AgentCronBudgetGatePolicy.evaluate(&ctx) {
            PermissionPolicyResult::Deny { message, .. } => {
                let message = message.expect("denial carries a message");
                assert!(message.contains('3'), "the gate value: {message}");
                assert!(
                    message.contains("不可达成"),
                    "posture cannot reach a higher budget: {message}"
                );
                assert!(message.contains("改道"), "reroute paths: {message}");
            }
            other => panic!("expected Deny, got {other:?}"),
        }
    }

    #[test]
    fn should_treat_env_files_as_sensitive_when_path_is_env_file() {
        assert!(is_sensitive_file(".env"));
        assert!(is_sensitive_file("/home/user/.env"));
        assert!(!is_sensitive_file(".env.example"));
        assert!(!is_sensitive_file(".env.sample"));
        assert!(!is_sensitive_file(".env.template"));
    }

    #[test]
    fn should_detect_ssh_private_keys_as_sensitive_when_path_is_private_key() {
        assert!(is_sensitive_file("id_rsa"));
        assert!(is_sensitive_file("/home/user/.ssh/id_rsa"));
        assert!(is_sensitive_file("id_ed25519"));
        assert!(!is_sensitive_file("id_rsa.pub"));
        assert!(!is_sensitive_file("id_ed25519.pub"));
    }

    #[test]
    fn should_detect_credentials_files_as_sensitive_when_path_contains_credentials() {
        assert!(is_sensitive_file("credentials.json"));
        assert!(is_sensitive_file("/root/.aws/credentials"));
        assert!(is_sensitive_file("/root/.gcp/credentials"));
    }

    #[test]
    fn should_not_flag_regular_files_as_sensitive_when_path_is_regular_file() {
        assert!(!is_sensitive_file("src/main.rs"));
        assert!(!is_sensitive_file("README.md"));
        assert!(!is_sensitive_file("package.json"));
    }

    #[test]
    fn should_detect_git_control_path_when_path_contains_dot_git_component() {
        assert!(is_git_control_path(".git/config"));
        assert!(is_git_control_path("/repo/.git/HEAD"));
        assert!(is_git_control_path("repo/.git/hooks/pre-commit"));
        assert!(!is_git_control_path("src/main.rs"));
        assert!(!is_git_control_path(".github/workflows/ci.yml"));
    }

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Evaluate a policy against a minimal Manual-mode context.
    fn evaluate(
        policy: &dyn PermissionPolicy,
        tool_name: &str,
        accesses: &[ToolAccess],
    ) -> PermissionPolicyResult {
        evaluate_with(policy, tool_name, accesses, &serde_json::Value::Null)
    }

    /// Evaluate a policy with explicit tool-call arguments.
    fn evaluate_with(
        policy: &dyn PermissionPolicy,
        tool_name: &str,
        accesses: &[ToolAccess],
        args: &serde_json::Value,
    ) -> PermissionPolicyResult {
        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let ctx = PermissionPolicyContext {
            tool_name,
            tool_call_id: "call-1",
            args,
            approval_rule: "",
            display: &display,
            accesses,
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };
        policy.evaluate(&ctx)
    }

    fn file_access(path: &str, operation: AccessOperation) -> ToolAccess {
        ToolAccess {
            kind: AccessKind::File,
            path: Some(path.to_string()),
            operation,
        }
    }

    /// Evaluate a fetch policy against a full FetchURL context: args carry
    /// the `url`, the approval rule is the matching host facet, and the
    /// net classification / session approvals / user rules are explicit.
    fn fetch_eval(
        policy: &dyn PermissionPolicy,
        url: &str,
        net_class: Option<(crate::tools::net_class::NetClass, Vec<std::net::IpAddr>)>,
        approvals: &[&str],
        rules: &[PermissionRule],
    ) -> PermissionPolicyResult {
        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let args = serde_json::json!({ "url": url });
        let approval_rule = crate::tools::net_class::host_of_url(url)
            .map(|host| crate::tools::net_class::fetch_host_facet(&host))
            .unwrap_or_else(|| "FetchURL".to_string());
        let approvals: HashSet<String> = approvals.iter().map(|s| s.to_string()).collect();
        let ctx = PermissionPolicyContext {
            tool_name: "FetchURL",
            tool_call_id: "call-1",
            args: &args,
            approval_rule: &approval_rule,
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules,
            session_approvals: &approvals,
            cancel: &cancel,
            net_class,
            turn_origin: Default::default(),
            command_text: None,
        };
        policy.evaluate(&ctx)
    }

    fn fetch_ip(s: &str) -> std::net::IpAddr {
        s.parse().unwrap()
    }

    // -----------------------------------------------------------------------
    // PrivateNetworkFetchDenyPolicy (ADR-010)
    // -----------------------------------------------------------------------

    /// Given a FetchURL call whose target resolves to the cloud metadata
    /// endpoint, when the deny policy evaluates it, then it denies with the
    /// metadata reason and a NEVER-bypass message naming the endpoint.
    #[test]
    fn should_deny_when_fetch_target_is_cloud_metadata() {
        let policy = PrivateNetworkFetchDenyPolicy;
        let result = fetch_eval(
            &policy,
            "http://169.254.169.254/latest/meta-data/",
            Some((
                crate::tools::net_class::NetClass::Metadata,
                vec![fetch_ip("169.254.169.254")],
            )),
            &[],
            &[],
        );
        match result {
            PermissionPolicyResult::Deny { reason, message } => {
                assert_eq!(reason.as_deref(), Some("cloud-metadata-endpoint"));
                let message = message.expect("a deny carries a user-visible message");
                assert!(
                    message.contains("cloud metadata endpoint"),
                    "message: {message}"
                );
                assert!(message.contains("169.254.169.254"), "message: {message}");
                assert!(message.contains("NEVER"), "message: {message}");
            }
            other => panic!("a metadata fetch must deny, got {other:?}"),
        }
    }

    /// Given a FetchURL call whose target is not a metadata endpoint, when
    /// the deny policy evaluates it, then it passes (public and askable
    /// targets are not this policy's business).
    #[test]
    fn should_pass_when_fetch_target_not_metadata() {
        let policy = PrivateNetworkFetchDenyPolicy;
        for (url, class, ip) in [
            (
                "http://93.184.216.34/",
                crate::tools::net_class::NetClass::Public,
                "93.184.216.34",
            ),
            (
                "http://10.0.0.1/x",
                crate::tools::net_class::NetClass::Askable,
                "10.0.0.1",
            ),
        ] {
            let result = fetch_eval(&policy, url, Some((class, vec![fetch_ip(ip)])), &[], &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Pass),
                "expected Pass for {url}, got {result:?}"
            );
        }
    }

    /// Given a FetchURL call whose target resolves to a private address,
    /// when the ask policy evaluates it, then it asks with an unattended
    /// denial marker and a reason naming the host and its segment.
    #[test]
    fn should_ask_when_fetch_target_askable() {
        let policy = PrivateNetworkFetchAskPolicy;
        let result = fetch_eval(
            &policy,
            "http://10.0.0.1/x",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("10.0.0.1")],
            )),
            &[],
            &[],
        );
        match result {
            PermissionPolicyResult::Ask {
                reason,
                deny_when_unattended,
                ..
            } => {
                assert!(
                    deny_when_unattended,
                    "a private ask must deny when unattended"
                );
                let reason = reason.expect("a private ask carries a reason");
                assert!(reason.contains("10.0.0.1"), "reason: {reason}");
                assert!(reason.contains("RFC1918"), "reason: {reason}");
            }
            other => panic!("an askable fetch must ask, got {other:?}"),
        }
    }

    /// Given a FetchURL call whose host resolves to a public address first
    /// and a private address second, when the ask policy evaluates it, then
    /// the reason names the segment of the address that triggered the ask
    /// (RFC1918), not the first resolved IP's segment (public).
    #[test]
    fn should_report_triggering_segment_name_when_first_ip_is_public() {
        let policy = PrivateNetworkFetchAskPolicy;
        let result = fetch_eval(
            &policy,
            "http://dns.test/",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("8.8.8.8"), fetch_ip("10.0.0.1")],
            )),
            &[],
            &[],
        );
        match result {
            PermissionPolicyResult::Ask { reason, .. } => {
                let reason = reason.expect("a private ask carries a reason");
                assert!(reason.contains("RFC1918"), "reason: {reason}");
                assert!(!reason.contains("public"), "reason: {reason}");
            }
            other => panic!("an askable fetch must ask, got {other:?}"),
        }
    }

    /// Given a session-approval memory entry covering the fetch host facet,
    /// when the ask policy evaluates the same host, then it passes — the
    /// user already approved this host for the session.
    #[test]
    fn should_pass_when_session_memory_covers_host() {
        let policy = PrivateNetworkFetchAskPolicy;
        let result = fetch_eval(
            &policy,
            "http://10.0.0.1/x",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("10.0.0.1")],
            )),
            &["FetchURL(host:10.0.0.1)"],
            &[],
        );
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    /// Given a user allow rule covering the fetch host facet, when the ask
    /// policy evaluates the host, then it passes — the user's standing
    /// allow replaces the ask.
    #[test]
    fn should_pass_when_user_allow_rule_covers_host() {
        let policy = PrivateNetworkFetchAskPolicy;
        let rules = vec![PermissionRule {
            decision: RuleDecision::Allow,
            scope: RuleScope::User,
            pattern: "FetchURL(host:10.0.0.1)".to_string(),
            reason: None,
        }];
        let result = fetch_eval(
            &policy,
            "http://10.0.0.1/x",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("10.0.0.1")],
            )),
            &[],
            &rules,
        );
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    /// Given a user allow rule whose host facet names a different host, when
    /// the ask policy evaluates a private fetch to another host, then it
    /// still asks — an allow for `other.host` never covers `10.0.0.1`.
    #[test]
    fn should_ask_when_allow_rule_host_does_not_match() {
        let policy = PrivateNetworkFetchAskPolicy;
        let rules = vec![PermissionRule {
            decision: RuleDecision::Allow,
            scope: RuleScope::User,
            pattern: "FetchURL(host:other.host)".to_string(),
            reason: None,
        }];
        let result = fetch_eval(
            &policy,
            "http://10.0.0.1/x",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("10.0.0.1")],
            )),
            &[],
            &rules,
        );
        assert!(
            matches!(result, PermissionPolicyResult::Ask { .. }),
            "an allow rule for a different host must not cover this target, \
             got {result:?}"
        );
    }

    /// Given a user allow rule using a glob pattern in the host facet, when
    /// the ask policy evaluates a matching-by-name private fetch, then it
    /// still asks — host facets match literally, glob support is future
    /// work, so an unapproved host stays behind the ask gate.
    #[test]
    fn should_ask_when_allow_rule_uses_glob_pattern() {
        let policy = PrivateNetworkFetchAskPolicy;
        let rules = vec![PermissionRule {
            decision: RuleDecision::Allow,
            scope: RuleScope::User,
            pattern: "FetchURL(host:*.internal)".to_string(),
            reason: None,
        }];
        let result = fetch_eval(
            &policy,
            "http://host.internal/x",
            Some((
                crate::tools::net_class::NetClass::Askable,
                vec![fetch_ip("10.0.0.1")],
            )),
            &[],
            &rules,
        );
        assert!(
            matches!(result, PermissionPolicyResult::Ask { .. }),
            "a glob allow rule must not match host facets literally, got \
             {result:?}"
        );
    }

    /// Given the private-network fetch approval flow, when
    /// `DEFAULT_APPROVE_TOOLS` is checked, then `FetchURL` must be present —
    /// the exemption pass-through (ADR-010) relies on the host-facet
    /// approval path, which only fires when the tool is approvable.
    #[test]
    fn should_keep_fetchurl_in_default_approve_tools_when_exemption_pass_through_depends_on_it() {
        assert!(
            DEFAULT_APPROVE_TOOLS.contains(&"FetchURL"),
            "FetchURL must stay in DEFAULT_APPROVE_TOOLS: the ADR-010 \
             private-network exemption pass-through depends on the host-facet \
             approval path it enables"
        );
    }

    /// Given a FetchURL call with no pre-resolved net classification (DNS
    /// failed or another tool), when the ask policy evaluates it, then it
    /// passes — the provider-layer enforcement still refuses private
    /// targets, so the chain stays out of the way.
    #[test]
    fn should_pass_when_net_class_absent() {
        for policy in [
            &PrivateNetworkFetchDenyPolicy as &dyn PermissionPolicy,
            &PrivateNetworkFetchAskPolicy,
        ] {
            let result = fetch_eval(policy, "http://example.invalid/", None, &[], &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Pass),
                "expected Pass without net_class, got {result:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // PlanModeGuardDenyPolicy
    // -----------------------------------------------------------------------

    #[test]
    fn should_pass_when_no_plan_manager() {
        let policy = PlanModeGuardDenyPolicy::new(None);
        let result = evaluate(&policy, "Write", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_plan_mode_is_inactive() {
        let policy = PlanModeGuardDenyPolicy::new(Some(Arc::new(PlanManager::new())));
        let result = evaluate(&policy, "Write", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_plan_mode_active_and_tool_is_allow_listed() {
        let plan = Arc::new(PlanManager::new());
        plan.enter("Explore and report".to_string()).unwrap();
        let policy = PlanModeGuardDenyPolicy::new(Some(plan));
        for tool in ["read", "glob", "grep", "enter_plan_mode", "exit_plan_mode"] {
            let result = evaluate(&policy, tool, &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Pass),
                "expected Pass for '{tool}', got {result:?}"
            );
        }
    }

    #[test]
    fn should_pass_when_plan_mode_active_and_read_tool_uses_pascal_case() {
        // Rust builtin tools use PascalCase names; the allow-list is snake_case.
        let plan = Arc::new(PlanManager::new());
        plan.enter("Explore".to_string()).unwrap();
        let policy = PlanModeGuardDenyPolicy::new(Some(plan));
        let result = evaluate(&policy, "Read", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_plan_mode_active_and_plan_controls_use_pascal_case() {
        // The rust builtins are PascalCase; the allow-list must recognize
        // both spellings or plan mode becomes a one-way door.
        let plan = Arc::new(PlanManager::new());
        plan.enter("Explore".to_string()).unwrap();
        let policy = PlanModeGuardDenyPolicy::new(Some(plan));
        for tool in ["EnterPlanMode", "ExitPlanMode", "AskUserQuestion"] {
            let result = evaluate(&policy, tool, &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Pass),
                "expected Pass for '{tool}', got {result:?}"
            );
        }
    }

    #[test]
    fn should_deny_when_plan_mode_active_and_tool_is_mutating() {
        let plan = Arc::new(PlanManager::new());
        plan.enter("Explore".to_string()).unwrap();
        let policy = PlanModeGuardDenyPolicy::new(Some(plan));
        for tool in ["Write", "Edit", "Bash", "TaskStop", "SetTimer", "Agent"] {
            let result = evaluate(&policy, tool, &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Deny { .. }),
                "expected Deny for '{tool}', got {result:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // AgentSwarmExclusiveDenyPolicy
    // -----------------------------------------------------------------------

    #[test]
    fn should_pass_when_agent_tool_evaluated_without_swarm_state() {
        let policy = AgentSwarmExclusiveDenyPolicy::new(None);
        let result = evaluate(&policy, "Agent", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_swarm_mode_inactive_and_agent_tool_called() {
        let policy =
            AgentSwarmExclusiveDenyPolicy::new(Some(Arc::new(Mutex::new(SwarmModeService::new()))));
        let result = evaluate(&policy, "Agent", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_deny_when_swarm_mode_active_and_agent_tool_called() {
        let swarm_mode = Arc::new(Mutex::new(SwarmModeService::new()));
        swarm_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter(SwarmModeTrigger::Manual);
        let policy = AgentSwarmExclusiveDenyPolicy::new(Some(swarm_mode));
        let result = evaluate(&policy, "Agent", &[]);
        assert!(matches!(result, PermissionPolicyResult::Deny { .. }));
    }

    #[test]
    fn should_pass_when_swarm_mode_active_and_non_agent_tool_called() {
        let swarm_mode = Arc::new(Mutex::new(SwarmModeService::new()));
        swarm_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter(SwarmModeTrigger::Manual);
        let policy = AgentSwarmExclusiveDenyPolicy::new(Some(swarm_mode));
        let result = evaluate(&policy, "Read", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    // -----------------------------------------------------------------------
    // SwarmModeAgentSwarmApprovePolicy
    // -----------------------------------------------------------------------

    #[test]
    fn should_pass_when_swarm_mode_inactive_and_agent_swarm_tool_called() {
        let policy = SwarmModeAgentSwarmApprovePolicy::new(Some(Arc::new(Mutex::new(
            SwarmModeService::new(),
        ))));
        let result = evaluate(&policy, "AgentSwarm", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_ask_when_swarm_mode_active_and_agent_swarm_tool_called() {
        let swarm_mode = Arc::new(Mutex::new(SwarmModeService::new()));
        swarm_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter(SwarmModeTrigger::Manual);
        let policy = SwarmModeAgentSwarmApprovePolicy::new(Some(swarm_mode));
        // Both the PascalCase (`AgentSwarm`) and snake-case (`agent-swarm`)
        // spellings must be recognized.
        for tool in ["AgentSwarm", "agent-swarm"] {
            let result = evaluate(&policy, tool, &[]);
            assert!(
                matches!(result, PermissionPolicyResult::Ask { .. }),
                "expected Ask for '{tool}', got {result:?}"
            );
        }
    }

    #[test]
    fn should_pass_when_swarm_mode_active_and_non_swarm_tool_called() {
        let swarm_mode = Arc::new(Mutex::new(SwarmModeService::new()));
        swarm_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter(SwarmModeTrigger::Manual);
        let policy = SwarmModeAgentSwarmApprovePolicy::new(Some(swarm_mode));
        let result = evaluate(&policy, "Read", &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_toggle_active_state_when_swarm_mode_entered_and_exited() {
        let mut state = SwarmModeService::new();
        assert!(!state.is_active());
        state.enter(SwarmModeTrigger::Manual);
        assert!(state.is_active());
        state.exit();
        assert!(!state.is_active());
    }

    // -----------------------------------------------------------------------
    // GitCwdWriteApprovePolicy
    // -----------------------------------------------------------------------

    #[test]
    fn should_ask_when_write_access_targets_git_dir() {
        let policy = GitCwdWriteApprovePolicy;
        let accesses = vec![file_access(".git/config", AccessOperation::Write)];
        let result = evaluate(&policy, "Write", &accesses);
        assert!(matches!(result, PermissionPolicyResult::Ask { .. }));
    }

    #[test]
    fn should_ask_when_read_write_access_targets_git_dir() {
        let policy = GitCwdWriteApprovePolicy;
        let accesses = vec![file_access("/repo/.git/HEAD", AccessOperation::ReadWrite)];
        let result = evaluate(&policy, "Edit", &accesses);
        assert!(matches!(result, PermissionPolicyResult::Ask { .. }));
    }

    #[test]
    fn should_pass_when_read_access_targets_git_dir() {
        // Reads of .git are gated by GitControlPathAccessAskPolicy instead.
        let policy = GitCwdWriteApprovePolicy;
        let accesses = vec![file_access(".git/config", AccessOperation::Read)];
        let result = evaluate(&policy, "Read", &accesses);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_write_access_targets_outside_git_dir() {
        let policy = GitCwdWriteApprovePolicy;
        let accesses = vec![file_access("/repo/src/main.rs", AccessOperation::Write)];
        let result = evaluate(&policy, "Write", &accesses);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    // -----------------------------------------------------------------------
    // Manager wiring
    // -----------------------------------------------------------------------

    #[test]
    fn should_deny_when_manager_evaluates_write_with_plan_mode_active() {
        let plan = Arc::new(PlanManager::new());
        plan.enter("Plan".to_string()).unwrap();
        let manager = PermissionManager::with_services(
            PermissionMode::Manual,
            Vec::new(),
            PermissionServices {
                plan: Some(plan),
                ..Default::default()
            },
        );

        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let args = serde_json::Value::Null;
        let ctx = PermissionPolicyContext {
            tool_name: "Write",
            tool_call_id: "call-1",
            args: &args,
            approval_rule: "",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };
        assert!(matches!(
            manager.evaluate(&ctx),
            PermissionPolicyResult::Deny { .. }
        ));
    }

    #[test]
    fn should_ask_for_plan_review_when_manager_evaluates_exit_plan_mode_with_plan_mode_active() {
        let plan = Arc::new(PlanManager::new());
        plan.enter("Step 1: do the thing".to_string()).unwrap();
        let manager = PermissionManager::with_services(
            PermissionMode::Yolo,
            Vec::new(),
            PermissionServices {
                plan: Some(plan),
                ..Default::default()
            },
        );
        let display = ToolInputDisplay::PlanReview {
            plan: "Step 1: do the thing".to_string(),
            path: None,
            options: Vec::new(),
        };
        let cancel = CancelToken::new();
        let ctx = PermissionPolicyContext {
            tool_name: "ExitPlanMode",
            tool_call_id: "call-1",
            args: &serde_json::Value::Null,
            approval_rule: "ExitPlanMode",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Yolo,
            rules: &[],
            session_approvals: &std::collections::HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };

        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Ask { reason, .. } => {
                assert_eq!(reason.as_deref(), Some("plan-review"));
            }
            other => panic!("expected Ask for ExitPlanMode under active plan mode, got {other:?}"),
        }
    }

    #[test]
    fn should_approve_when_manager_evaluates_exit_plan_mode_in_auto_mode_with_plan_mode_active() {
        // Auto mode intentionally skips the plan review (ADR-005/auto
        // semantics: auto-approve runs at chain position 5, ahead of the
        // review-ask at 9) — this test locks that contract.
        let plan = Arc::new(PlanManager::new());
        plan.enter("Step 1: do the thing".to_string()).unwrap();
        let manager = PermissionManager::with_services(
            PermissionMode::Auto,
            Vec::new(),
            PermissionServices {
                plan: Some(plan),
                ..Default::default()
            },
        );
        let display = ToolInputDisplay::PlanReview {
            plan: "Step 1: do the thing".to_string(),
            path: None,
            options: Vec::new(),
        };
        let cancel = CancelToken::new();
        let ctx = PermissionPolicyContext {
            tool_name: "ExitPlanMode",
            tool_call_id: "call-1",
            args: &serde_json::Value::Null,
            approval_rule: "ExitPlanMode",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Auto,
            rules: &[],
            session_approvals: &std::collections::HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };

        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Approve { .. } => {}
            other => panic!("expected Approve for ExitPlanMode in auto mode, got {other:?}"),
        }
    }

    #[test]
    fn should_approve_when_manager_evaluates_read_with_plan_mode_active() {
        let plan = Arc::new(PlanManager::new());
        plan.enter("Plan".to_string()).unwrap();
        let manager = PermissionManager::with_services(
            PermissionMode::Manual,
            Vec::new(),
            PermissionServices {
                plan: Some(plan),
                ..Default::default()
            },
        );

        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let args = serde_json::Value::Null;
        let ctx = PermissionPolicyContext {
            tool_name: "Read",
            tool_call_id: "call-1",
            args: &args,
            approval_rule: "",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };
        // The plan-mode guard passes for read tools; DefaultToolApprovePolicy
        // then approves.
        assert!(matches!(
            manager.evaluate(&ctx),
            PermissionPolicyResult::Approve { .. }
        ));
    }

    #[test]
    fn should_deny_when_manager_evaluates_agent_with_swarm_mode_active() {
        let swarm_mode = Arc::new(Mutex::new(SwarmModeService::new()));
        swarm_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .enter(SwarmModeTrigger::Manual);
        let manager = PermissionManager::with_services(
            PermissionMode::Manual,
            Vec::new(),
            PermissionServices {
                swarm_mode: Some(swarm_mode),
                ..Default::default()
            },
        );

        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let args = serde_json::Value::Null;
        let ctx = PermissionPolicyContext {
            tool_name: "Agent",
            tool_call_id: "call-1",
            args: &args,
            approval_rule: "",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };
        assert!(matches!(
            manager.evaluate(&ctx),
            PermissionPolicyResult::Deny { .. }
        ));
    }

    // -----------------------------------------------------------------------
    // WorkspaceBoundaryPolicy (plan 2026-10-10-sandbox-path-permission, D2)
    // -----------------------------------------------------------------------

    /// Evaluate a boundary-policy context with the given tool, args, and rules.
    fn evaluate_boundary(
        policy: &dyn PermissionPolicy,
        tool_name: &str,
        args: &serde_json::Value,
        rules: &[PermissionRule],
    ) -> PermissionPolicyResult {
        let cancel = CancelToken::new();
        let display = ToolInputDisplay::Generic {
            summary: crate::session::approval_payload::NonEmptyString::new("test")
                .expect("literal summary is non-empty"),
        };
        let ctx = PermissionPolicyContext {
            tool_name,
            tool_call_id: "call-1",
            args,
            approval_rule: "",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules,
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        };
        policy.evaluate(&ctx)
    }

    /// A `path:`-prefixed rule whose glob suffix is `suffix`.
    fn path_rule(decision: RuleDecision, suffix: &str) -> PermissionRule {
        PermissionRule {
            decision,
            scope: RuleScope::User,
            pattern: format!("path:{suffix}"),
            reason: None,
        }
    }

    /// A sandbox rooted at `root`, an unrelated outside tempdir, and a
    /// canonical outside file — the fixture every outside-shape test needs.
    fn outside_file_fixture() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let file = outside.path().join("secret.txt");
        std::fs::write(&file, "s3cret").unwrap();
        (root, outside, file.canonicalize().unwrap())
    }

    #[test]
    fn should_pass_when_workspace_paths_are_not_wired() {
        let policy = WorkspaceBoundaryPolicy::new(None);
        let args = serde_json::json!({ "path": "/etc/hosts" });
        let result = evaluate_boundary(&policy, "Read", &args, &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_tool_is_not_a_file_tool() {
        let (root, _outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "path": file });
        let result = evaluate_boundary(&policy, "Bash", &args, &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_args_carry_no_path() {
        let (root, _outside, _file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let result = evaluate_boundary(&policy, "Read", &serde_json::json!({}), &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_path_arg_is_not_a_string() {
        let (root, _outside, _file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let result = evaluate_boundary(&policy, "Read", &serde_json::json!({ "path": 42 }), &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_path_arg_is_empty() {
        let (root, _outside, _file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let result = evaluate_boundary(&policy, "Read", &serde_json::json!({ "path": "" }), &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_path_is_inside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("notes.txt");
        std::fs::write(&inside, "in").unwrap();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "path": inside });
        let result = evaluate_boundary(&policy, "Read", &args, &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_path_is_a_relative_dotdot_escape() {
        let root = tempfile::tempdir().unwrap();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "path": "../secret.txt" });
        let result = evaluate_boundary(&policy, "Read", &args, &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_ask_with_parent_grant_dir_when_outside_file_path_and_no_rule_matches() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &[]) {
            PermissionPolicyResult::Ask {
                reason, grant_dir, ..
            } => {
                assert_eq!(
                    reason.as_deref(),
                    Some("the path is outside the workspace sandbox")
                );
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(outside.path().canonicalize().unwrap().as_path())
                );
            }
            other => panic!("an outside read must ask, got {other:?}"),
        }
    }

    /// Given a Read call with top-level `path`, When the target is outside
    /// the sandbox, Then the boundary policy asks with the parent grant_dir.
    #[test]
    fn should_ask_when_read_path_targets_an_outside_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &[]) {
            PermissionPolicyResult::Ask {
                reason, grant_dir, ..
            } => {
                assert_eq!(
                    reason.as_deref(),
                    Some("the path is outside the workspace sandbox")
                );
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(outside.path().canonicalize().unwrap().as_path())
                );
            }
            other => panic!("an outside read path must ask, got {other:?}"),
        }
    }

    /// Given a legacy Read call using single-entry `reads[]` (replay / pre-hoist args), When an
    /// entry targets a file outside the sandbox, Then the boundary policy
    /// still asks with the parent grant_dir — the extraction must not
    /// silently Pass just because the path moved off the top-level `path`
    /// key (the regression the batch-read shape introduced).
    #[test]
    fn should_ask_when_a_reads_entry_targets_an_outside_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({ "reads": [{ "path": file }] });
        match evaluate_boundary(&policy, "Read", &args, &[]) {
            PermissionPolicyResult::Ask {
                reason, grant_dir, ..
            } => {
                assert_eq!(
                    reason.as_deref(),
                    Some("the path is outside the workspace sandbox")
                );
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(outside.path().canonicalize().unwrap().as_path())
                );
            }
            other => panic!("an outside batch-read entry must ask, got {other:?}"),
        }
    }

    /// Given a legacy Read call using multi-entry `reads[]` where every entry
    /// targets a file outside the sandbox, When the first entry's ask is
    /// resolved (the boundary policy consults entries in order and stops at
    /// the first outside target), Then the ask names that entry's parent as
    /// the grant_dir — the multi-entry shape still yields one deterministic
    /// ask, not a Pass.
    #[test]
    fn should_ask_for_the_first_outside_entry_when_a_batch_spans_multiple_outside_dirs() {
        let (root, outside, file) = outside_file_fixture();
        let other_outside = tempfile::tempdir().unwrap();
        let other_file = other_outside.path().join("other.txt");
        std::fs::write(&other_file, "other").unwrap();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({
            "reads": [
                { "path": file },
                { "path": other_file.canonicalize().unwrap() }
            ]
        });
        match evaluate_boundary(&policy, "Read", &args, &[]) {
            PermissionPolicyResult::Ask { grant_dir, .. } => assert_eq!(
                grant_dir.as_deref(),
                Some(outside.path().canonicalize().unwrap().as_path()),
                "the first outside entry's parent is the grant dir"
            ),
            other => panic!("a batch with outside entries must ask, got {other:?}"),
        }
    }

    /// Given a legacy Read call using multi-entry `reads[]` whose entries are
    /// all inside the sandbox, When the boundary policy evaluates it, Then it
    /// passes — legacy reads[] extraction must not turn inside reads into asks.
    #[test]
    fn should_pass_when_every_reads_entry_is_inside_the_workspace() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "a").unwrap();
        std::fs::write(root.path().join("b.txt"), "b").unwrap();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({
            "reads": [
                { "path": root.path().join("a.txt") },
                { "path": root.path().join("b.txt") }
            ]
        });
        let result = evaluate_boundary(&policy, "Read", &args, &[]);
        assert!(matches!(result, PermissionPolicyResult::Pass));
    }

    /// Given an Edit call targeting a path outside the sandbox, When the
    /// boundary policy evaluates it, Then it asks with the parent grant_dir.
    #[test]
    fn should_ask_when_an_edit_targets_an_outside_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let args = serde_json::json!({
            "path": file,
            "old_string": "s3cret",
            "new_string": "renamed"
        });
        match evaluate_boundary(&policy, "Edit", &args, &[]) {
            PermissionPolicyResult::Ask { grant_dir, .. } => assert_eq!(
                grant_dir.as_deref(),
                Some(outside.path().canonicalize().unwrap().as_path())
            ),
            other => panic!("an outside edit must ask, got {other:?}"),
        }
    }

    /// Given an outside path and no rule, when each of the six boundary tools
    /// requests it, then the ask carries the grant_dir of the right category:
    /// the canonical path itself for search roots (Glob/Grep, whose argument
    /// is a directory), its parent for file targets.
    #[test]
    fn should_ask_with_grant_dir_by_tool_category_when_path_is_outside_and_no_rule_matches() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let canonical_dir = outside.path().canonicalize().unwrap();

        for tool in ["Glob", "Grep"] {
            let args = serde_json::json!({ "path": canonical_dir });
            match evaluate_boundary(&policy, tool, &args, &[]) {
                PermissionPolicyResult::Ask { grant_dir, .. } => assert_eq!(
                    grant_dir.as_deref(),
                    Some(canonical_dir.as_path()),
                    "grant_dir for {tool}"
                ),
                other => panic!("an outside {tool} must ask, got {other:?}"),
            }
        }
        for tool in ["Read", "Write", "Edit", "ReadMediaFile"] {
            let args = serde_json::json!({ "path": file });
            match evaluate_boundary(&policy, tool, &args, &[]) {
                PermissionPolicyResult::Ask { grant_dir, .. } => assert_eq!(
                    grant_dir.as_deref(),
                    Some(canonical_dir.as_path()),
                    "grant_dir for {tool}"
                ),
                other => panic!("an outside {tool} must ask, got {other:?}"),
            }
        }
    }

    #[test]
    fn should_approve_when_a_path_rule_allows_the_canonical_path() {
        let (root, _outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let glob = format!("{}/**", file.parent().unwrap().to_string_lossy());
        let rules = vec![path_rule(RuleDecision::Allow, &glob)];
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &rules) {
            PermissionPolicyResult::Approve { reason } => {
                assert_eq!(reason.as_deref(), Some("outside-sandbox path rule"));
            }
            other => panic!("a path: allow rule must approve, got {other:?}"),
        }
    }

    #[test]
    fn should_deny_when_a_path_rule_denies_the_canonical_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        // The user's rule is written as `path:/…/outside/**` — the `**` must
        // reach the nested file through the canonical path (the policy matches
        // the canonical form, so the glob is built from the canonical dir).
        let glob = format!(
            "{}/**",
            outside.path().canonicalize().unwrap().to_string_lossy()
        );
        let rules = vec![path_rule(RuleDecision::Deny, &glob)];
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &rules) {
            PermissionPolicyResult::Deny { reason, message } => {
                assert_eq!(reason.as_deref(), Some("outside-sandbox path rule"));
                let message = message.expect("a deny carries a user-visible message");
                assert!(
                    message.contains(
                        &outside
                            .path()
                            .canonicalize()
                            .unwrap()
                            .to_string_lossy()
                            .to_string()
                    ),
                    "the message must name the matching pattern: {message}"
                );
                assert!(message.contains("is denied by rule"), "message: {message}");
            }
            other => panic!("a path: deny rule must deny, got {other:?}"),
        }
    }

    #[test]
    fn should_ask_when_a_path_rule_asks_for_the_canonical_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let glob = format!(
            "{}/**",
            outside.path().canonicalize().unwrap().to_string_lossy()
        );
        let rules = vec![path_rule(RuleDecision::Ask, &glob)];
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &rules) {
            PermissionPolicyResult::Ask {
                reason, grant_dir, ..
            } => {
                assert_eq!(reason.as_deref(), Some("outside-sandbox path rule"));
                assert!(grant_dir.is_some(), "an ask rule still grants a dir");
            }
            other => panic!("a path: ask rule must ask, got {other:?}"),
        }
    }

    #[test]
    fn should_use_the_first_matching_path_rule_when_multiple_rules_match() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let glob = format!(
            "{}/**",
            outside.path().canonicalize().unwrap().to_string_lossy()
        );
        let args = serde_json::json!({ "path": file });

        // allow first, deny second → the first (allow) wins.
        let rules = vec![
            path_rule(RuleDecision::Allow, &glob),
            path_rule(RuleDecision::Deny, &glob),
        ];
        assert!(
            matches!(
                evaluate_boundary(&policy, "Read", &args, &rules),
                PermissionPolicyResult::Approve { .. }
            ),
            "the first matching rule must win"
        );
        // deny first, allow second → the first (deny) wins.
        let rules = vec![
            path_rule(RuleDecision::Deny, &glob),
            path_rule(RuleDecision::Allow, &glob),
        ];
        assert!(
            matches!(
                evaluate_boundary(&policy, "Read", &args, &rules),
                PermissionPolicyResult::Deny { .. }
            ),
            "the first matching rule must win"
        );
    }

    #[test]
    fn should_ask_with_default_reason_when_no_path_rule_matches() {
        let (root, _outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        // A path: rule scoped to an unrelated directory does not match → the
        // default outside ask applies, the allow rule is skipped.
        let rules = vec![path_rule(RuleDecision::Allow, "/elsewhere/**")];
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &rules) {
            PermissionPolicyResult::Ask { reason, .. } => assert_eq!(
                reason.as_deref(),
                Some("the path is outside the workspace sandbox")
            ),
            other => panic!("a non-matching path: rule must not decide, got {other:?}"),
        }
    }

    #[test]
    fn should_ignore_rules_without_the_path_prefix_when_evaluating() {
        let (root, _outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        // A plain tool-name deny rule must not be interpreted as a path rule
        // — this policy only speaks the `path:` prefix (plan D2).
        let rules = vec![PermissionRule {
            decision: RuleDecision::Deny,
            scope: RuleScope::User,
            pattern: "Read".to_string(),
            reason: None,
        }];
        let args = serde_json::json!({ "path": file });
        let result = evaluate_boundary(&policy, "Read", &args, &rules);
        assert!(
            matches!(result, PermissionPolicyResult::Ask { .. }),
            "tool-name rules are not path rules: {result:?}"
        );
    }

    /// Given a `path:` deny rule matching an outside path, when the
    /// WorkspaceBoundaryPolicy denies it, then the deny message carries the
    /// NEVER-bypass contract (plan D4): sandbox/permission refusals must
    /// never point the model at an alternative access route.
    #[test]
    fn should_append_the_never_bypass_contract_when_a_path_rule_denies_an_outside_path() {
        let (root, outside, file) = outside_file_fixture();
        let policy =
            WorkspaceBoundaryPolicy::new(Some(Arc::new(WorkspacePaths::new(root.path().into()))));
        let glob = format!(
            "{}/**",
            outside.path().canonicalize().unwrap().to_string_lossy()
        );
        let rules = vec![path_rule(RuleDecision::Deny, &glob)];
        let args = serde_json::json!({ "path": file });
        match evaluate_boundary(&policy, "Read", &args, &rules) {
            PermissionPolicyResult::Deny { message, .. } => {
                let message = message.expect("a deny carries a user-visible message");
                assert!(
                    message.contains(OUTSIDE_SANDBOX_DENIAL_CONTRACT),
                    "the deny message must carry the NEVER-bypass contract: {message}"
                );
            }
            other => panic!("a path: deny rule must deny, got {other:?}"),
        }
    }

    /// Given the NEVER-bypass contract, when it is checked as model-facing
    /// copy, then it names no concrete tool — "other tools" is generic, and
    /// naming a specific tool would be the alternative-route hint the
    /// contract exists to forbid.
    #[test]
    fn should_not_name_concrete_tools_in_the_outside_sandbox_denial_contract() {
        for banned in [
            "Bash",
            "Grep",
            "Glob",
            "Read",
            "Write",
            "Edit",
            "ReadMediaFile",
        ] {
            assert!(
                !OUTSIDE_SANDBOX_DENIAL_CONTRACT.contains(banned),
                "the NEVER-bypass contract must not name '{banned}': \
                 {OUTSIDE_SANDBOX_DENIAL_CONTRACT}"
            );
        }
    }

    // ------------------------------------------------------------------
    // Bash command-text rules (BH1)
    // ------------------------------------------------------------------

    fn rule(decision: RuleDecision, pattern: &str) -> PermissionRule {
        PermissionRule {
            decision,
            scope: RuleScope::User,
            pattern: pattern.to_string(),
            reason: None,
        }
    }

    fn eval_bash(
        policy: &dyn PermissionPolicy,
        command: &str,
        rules: &[PermissionRule],
        approvals: &[&str],
    ) -> PermissionPolicyResult {
        let args = serde_json::json!({ "command": command });
        let display = ToolInputDisplay::Command {
            command: command.to_string(),
            cwd: None,
            danger: None,
        };
        let cancel = CancelToken::new();
        let approvals: HashSet<String> = approvals.iter().map(|s| s.to_string()).collect();
        let ctx = PermissionPolicyContext {
            tool_name: "Bash",
            tool_call_id: "c1",
            args: &args,
            approval_rule: "Bash",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules,
            session_approvals: &approvals,
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: Some(command),
        };
        policy.evaluate(&ctx)
    }

    #[test]
    fn should_deny_a_command_matching_a_user_deny_rule() {
        let rules = [rule(RuleDecision::Deny, "Bash(rm *)")];
        let r = eval_bash(
            &UserConfiguredDenyPolicy::default(),
            "rm -rf /tmp/x",
            &rules,
            &[],
        );
        assert!(matches!(r, PermissionPolicyResult::Deny { .. }));
    }

    #[test]
    fn should_approve_a_command_matching_a_user_allow_rule() {
        let rules = [rule(RuleDecision::Allow, "Bash(git status)")];
        let r = eval_bash(
            &UserConfiguredAllowPolicy::default(),
            "git status",
            &rules,
            &[],
        );
        assert!(matches!(r, PermissionPolicyResult::Approve { .. }));
    }

    #[test]
    fn should_not_approve_a_different_command_of_the_same_tool() {
        let rules = [rule(RuleDecision::Allow, "Bash(git status)")];
        let r = eval_bash(
            &UserConfiguredAllowPolicy::default(),
            "git push",
            &rules,
            &[],
        );
        assert!(matches!(r, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_ask_when_a_user_ask_rule_matches_the_command() {
        let rules = [rule(RuleDecision::Ask, "Bash(git push*)")];
        let r = eval_bash(
            &UserConfiguredAskPolicy::default(),
            "git push origin x",
            &rules,
            &[],
        );
        assert!(matches!(r, PermissionPolicyResult::Ask { .. }));
    }

    #[test]
    fn should_not_ask_again_when_the_same_command_was_approved_for_the_session() {
        let r = eval_bash(
            &SessionApprovalHistoryPolicy::default(),
            "git status",
            &[],
            &["Bash(git status)"],
        );
        assert!(matches!(r, PermissionPolicyResult::Approve { .. }));
    }

    #[test]
    fn should_ask_again_when_only_the_arguments_differ() {
        let r = eval_bash(
            &SessionApprovalHistoryPolicy::default(),
            "git status --short",
            &[],
            &["Bash(git status)"],
        );
        assert!(matches!(r, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_still_match_a_legacy_bare_bash_session_approval() {
        let r = eval_bash(
            &SessionApprovalHistoryPolicy::default(),
            "anything",
            &[],
            &["Bash"],
        );
        assert!(matches!(r, PermissionPolicyResult::Approve { .. }));
    }

    // -----------------------------------------------------------------------
    // BashExecutionDirectoryAskPolicy (US-BH10)
    // -----------------------------------------------------------------------

    fn eval_dir(
        policy: &dyn PermissionPolicy,
        args: serde_json::Value,
        command: &str,
    ) -> PermissionPolicyResult {
        let display = ToolInputDisplay::Command {
            command: command.to_string(),
            cwd: None,
            danger: None,
        };
        let cancel = CancelToken::new();
        let ctx = PermissionPolicyContext {
            tool_name: "Bash",
            tool_call_id: "c1",
            args: &args,
            approval_rule: "Bash",
            display: &display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &HashSet::new(),
            cancel: &cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: Some(command),
        };
        policy.evaluate(&ctx)
    }

    fn dir_policy(root: &tempfile::TempDir) -> BashExecutionDirectoryAskPolicy {
        BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            None,
        )
    }

    /// A home-fixture bundle for the protected-directory review: a tempdir
    /// standing in for the OS user home, with `Desktop` / `Documents` /
    /// `Downloads` created under it, and a policy wired with both the
    /// sandbox and that home.
    #[allow(clippy::type_complexity)]
    fn home_fixture() -> (
        tempfile::TempDir,
        BashExecutionDirectoryAskPolicy,
        Arc<PathBuf>,
    ) {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        for category in PROTECTED_HOME_CATEGORIES {
            std::fs::create_dir(home.path().join(category)).unwrap();
        }
        let os_home: Arc<PathBuf> = Arc::new(home.path().to_path_buf());
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            Some(Arc::clone(&os_home)),
        );
        (home, policy, os_home)
    }

    #[test]
    fn should_ask_when_the_explicit_cwd_lies_outside_the_workspace() {
        let (root, outside, _f) = outside_file_fixture();
        let args = serde_json::json!({ "command": "ls", "cwd": outside.path() });
        let r = eval_dir(&dir_policy(&root), args, "ls");
        // SDR-009 decision 4: an internal-identifier site — the plain
        // outside-sandbox ask carries no hint (the display's own `cwd` is
        // the fact), so the card gains no explanatory noise.
        match r {
            PermissionPolicyResult::Ask { hint, .. } => assert!(hint.is_none()),
            other => panic!("an outside cwd must Ask, got {other:?}"),
        }
    }

    #[test]
    fn should_ask_when_a_directory_switch_target_lies_outside_the_workspace() {
        let (root, outside, _f) = outside_file_fixture();
        let cmd = format!("cd {} && ls", outside.path().display());
        let r = eval_dir(
            &dir_policy(&root),
            serde_json::json!({ "command": cmd }),
            &cmd,
        );
        assert!(matches!(r, PermissionPolicyResult::Ask { .. }));
    }

    /// Given a cd whose outside target is a quoted path with spaces, When
    /// the execution-directory review runs, Then it asks and carries the
    /// full target as the grant dir (US-PG2).
    #[test]
    fn should_ask_for_a_quoted_outside_target_with_spaces_when_reviewing_cd() {
        let (root, _outside, _f) = outside_file_fixture();
        let outside_dir = tempfile::tempdir().unwrap();
        let spaced = outside_dir.path().join("my dir");
        std::fs::create_dir(&spaced).unwrap();
        let paths = Arc::new(WorkspacePaths::new(root.path().into()));
        let policy = BashExecutionDirectoryAskPolicy::new(Some(paths), None);
        let cmd = format!("cd \"{}\" && ls", spaced.display());
        let r = eval_dir(&policy, serde_json::json!({ "command": &cmd }), &cmd);
        let PermissionPolicyResult::Ask { grant_dir, .. } = r else {
            panic!("an outside quoted target must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(spaced.canonicalize().unwrap()));
    }

    #[test]
    fn should_pass_when_the_cwd_and_every_switch_target_lie_inside() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let args = serde_json::json!({ "command": "cd src && ls", "cwd": root.path() });
        let r = eval_dir(&dir_policy(&root), args, "cd src && ls");
        assert!(matches!(r, PermissionPolicyResult::Pass));
        let r = eval_dir(
            &dir_policy(&root),
            serde_json::json!({ "command": "ls" }),
            "ls",
        );
        assert!(matches!(r, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_pass_when_workspace_paths_are_not_wired_for_directory_review() {
        let args = serde_json::json!({ "command": "ls", "cwd": "/etc" });
        let r = eval_dir(
            &BashExecutionDirectoryAskPolicy::new(None, None),
            args,
            "cd /etc",
        );
        assert!(matches!(r, PermissionPolicyResult::Pass));
    }

    #[test]
    fn should_carry_the_outside_directory_as_the_grant_dir() {
        let (root, outside, _f) = outside_file_fixture();
        let args = serde_json::json!({ "command": "ls", "cwd": outside.path() });
        let r = eval_dir(&dir_policy(&root), args, "ls");
        let PermissionPolicyResult::Ask { grant_dir, .. } = r else {
            panic!("expected Ask");
        };
        assert_eq!(grant_dir, Some(outside.path().canonicalize().unwrap()));
    }

    /// Given a wired sandbox and a relative `cwd` whose `..` chain pushes out
    /// of the workspace, When the Bash execution-directory review runs, Then
    /// it asks instead of passing — the Bash tool layer has no cwd validation
    /// of its own, so the escape shape would otherwise run unreviewed (and
    /// with no `grant_dir`, since a relative escape has no canonical outside
    /// path to authorize).
    #[test]
    fn should_ask_when_the_explicit_cwd_escapes_the_workspace_via_parent_segments() {
        let root = tempfile::tempdir().unwrap();
        let args = serde_json::json!({ "command": "ls", "cwd": "../../outside" });
        let r = eval_dir(&dir_policy(&root), args, "ls");
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("a relative parent-segment cwd must ask, got {r:?}");
        };
        assert!(
            grant_dir.is_none(),
            "a relative escape carries no grant dir"
        );
        assert!(
            reason
                .as_deref()
                .is_some_and(|reason| reason.contains("escapes the workspace sandbox")),
            "reason names the escape: {reason:?}"
        );
    }

    #[test]
    fn should_keep_an_unresolvable_directory_switch_in_the_match_string() {
        let root = tempfile::tempdir().unwrap();
        let ws = WorkspacePaths::new(root.path().into());
        let allow = [rule(RuleDecision::Allow, "Bash(git status)")];
        let policy = UserConfiguredAllowPolicy::new(Some(Arc::new(ws)));
        // resolvable in-workspace cd is stripped → rule matches
        std::fs::create_dir(root.path().join("src")).unwrap();
        let r = eval_bash(&policy, "cd src && git status", &allow, &[]);
        assert!(matches!(r, PermissionPolicyResult::Approve { .. }));
        // variable target stays a segment → rule must not match
        let r = eval_bash(&policy, "cd $X && git status", &allow, &[]);
        assert!(matches!(r, PermissionPolicyResult::Pass));
    }

    /// Given a wired sandbox and a `~`-prefixed directory switch, When the
    /// directory review runs (US-BH11: os_home wired), Then a narrow allow
    /// rule still does not auto-grant it AND the review itself no longer
    /// silently skips — an unclassified home target (`~/x`) asks
    /// conservatively. (Flipped from the pre-BH11 silent-skip semantics.)
    #[test]
    fn should_not_cover_a_home_prefixed_directory_switch_with_a_narrow_allow_rule() {
        // Given a wired sandbox and a narrow allow rule for the trailing command
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let ws = WorkspacePaths::new(root.path().into());
        let allow = [rule(RuleDecision::Allow, "Bash(ls)")];
        let policy = UserConfiguredAllowPolicy::new(Some(Arc::new(ws)));
        let r = eval_bash(&policy, "cd ~/x && ls", &allow, &[]);
        // Then the rule does not match — the `~` target is not statically
        // resolvable, so the segment stays in the match string (it is never
        // auto-granted; the directory review below takes over instead of
        // silently skipping).
        assert!(
            matches!(r, PermissionPolicyResult::Pass),
            "a narrow allow rule must not cover a home-prefixed directory switch"
        );
        let dir_policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            Some(Arc::new(home.path().to_path_buf())),
        );
        let r = eval_dir(
            &dir_policy,
            serde_json::json!({ "command": "cd ~/x && ls" }),
            "cd ~/x && ls",
        );
        // US-BH11 behavior change: the `~` target now asks conservatively
        // (it cannot be statically classified), it is no longer skipped.
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("an unclassified home-prefixed switch must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(home.path().join("x")));
        assert!(
            reason
                .as_deref()
                .is_some_and(|reason| reason.contains("cannot be statically classified")),
            "reason names the unclassified home target: {reason:?}"
        );
    }

    // ------------------------------------------------------------------
    // Protected home directories (US-BH11 / B-ADR-17)
    // ------------------------------------------------------------------

    /// Given an os_home wired policy and a `cd ~/Desktop` switch, When the
    /// directory review runs, Then it asks with the protected-dir reason
    /// and the expanded Desktop directory as the grant_dir.
    #[test]
    fn should_ask_before_touching_a_protected_desktop_directory() {
        let (home, policy, os_home) = home_fixture();
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "ls ~/Desktop" }),
            "ls ~/Desktop",
        );
        let PermissionPolicyResult::Ask {
            reason,
            grant_dir,
            hint,
            ..
        } = r
        else {
            panic!("a protected Desktop target must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(os_home.join("Desktop")));
        assert_eq!(reason.as_deref(), Some(PROTECTED_DIR_ASK_REASON));
        // SDR-009 decision 4: a protected area is one of the two facts the
        // parameters cannot reveal — the card must say so.
        assert_eq!(
            hint,
            Some(ApprovalHint::ProtectedArea {
                text: NonEmptyString::new(PROTECTED_DIR_ASK_REASON).unwrap(),
            })
        );
        let _ = home; // fixture owns the tempdir lifetime
    }

    /// Given a command whose plain argument mentions a protected home
    /// directory (`cp x ~/Downloads/y`), When the directory review runs,
    /// Then it asks — the scan is not limited to cwd/cd segments.
    #[test]
    fn should_ask_when_the_command_argument_mentions_a_protected_directory() {
        let (_home, policy, os_home) = home_fixture();
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "cp x ~/Downloads/y" }),
            "cp x ~/Downloads/y",
        );
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("a protected Downloads argument must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(os_home.join("Downloads")));
        assert_eq!(reason.as_deref(), Some(PROTECTED_DIR_ASK_REASON));
    }

    /// Given a command that writes the home-absolute expanded form
    /// (`/Users/<home>/Desktop`) instead of the `~` shorthand, When the
    /// review runs, Then it still asks with the expanded dir as grant_dir.
    #[test]
    fn should_ask_via_the_expanded_absolute_form() {
        let (_home, policy, os_home) = home_fixture();
        let cmd = format!("cp x {}/Desktop/y", os_home.display());
        let r = eval_dir(&policy, serde_json::json!({ "command": &cmd }), &cmd);
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("an expanded-form protected target must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(os_home.join("Desktop")));
        assert_eq!(reason.as_deref(), Some(PROTECTED_DIR_ASK_REASON));
    }

    /// Given the sandbox has been widened with the granted protected dir
    /// (the grant pipeline applied), When the same command is re-run within
    /// the session, Then the review no longer asks — the granted dir is now
    /// inside the sandbox, so a fresh `classify` returns `Inside`.
    #[test]
    fn should_not_re_ask_after_the_directory_was_granted_this_session() {
        let (root, _outside, _f) = outside_file_fixture();
        let home = tempfile::tempdir().unwrap();
        let desktop = home.path().join("Desktop");
        std::fs::create_dir(&desktop).unwrap();
        let paths = Arc::new(WorkspacePaths::new(root.path().into()));
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::clone(&paths)),
            Some(Arc::new(home.path().to_path_buf())),
        );
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "ls ~/Desktop" }),
            "ls ~/Desktop",
        );
        assert!(
            matches!(r, PermissionPolicyResult::Ask { .. }),
            "the first touch must Ask"
        );
        // The user grants the directory (session scope) — the grant sink
        // widens the shared sandbox, exactly what the hooks.rs pipeline does.
        paths.add_additional(desktop.clone());
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "ls ~/Desktop" }),
            "ls ~/Desktop",
        );
        assert!(
            matches!(r, PermissionPolicyResult::Pass),
            "the granted directory must not re-ask, got {r:?}"
        );
    }

    /// Given an os_home wired policy and a `~` target that matches no
    /// protected category (`cd ~/somewhere`), When the review runs, Then it
    /// still asks conservatively — home targets are no longer silently
    /// skipped (behavior change).
    #[test]
    fn should_still_ask_conservatively_for_an_unclassified_home_target() {
        let (_home, policy, os_home) = home_fixture();
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "cd ~/somewhere && ls" }),
            "cd ~/somewhere && ls",
        );
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("an unclassified home target must Ask conservatively, got {r:?}");
        };
        assert_eq!(
            grant_dir,
            Some(os_home.join("somewhere")),
            "the conservative ask carries the expanded target as grant_dir"
        );
        assert_eq!(reason.as_deref(), Some(UNCLASSIFIED_HOME_ASK_REASON));
    }

    /// Given os_home is not wired (legacy hosts), When a `~`-prefixed
    /// command runs, Then the review keeps the legacy silent skip — it
    /// passes, adding no new behavior.
    #[test]
    fn should_keep_the_legacy_skip_when_os_home_is_not_wired() {
        let root = tempfile::tempdir().unwrap();
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            None,
        );
        for cmd in ["ls ~/Desktop", "cp x ~/Downloads/y", "cd ~/somewhere && ls"] {
            let r = eval_dir(&policy, serde_json::json!({ "command": cmd }), cmd);
            assert!(
                matches!(r, PermissionPolicyResult::Pass),
                "unwired os_home must keep the legacy skip for '{cmd}', got {r:?}"
            );
        }
    }

    /// Given a command whose prose mentions "Desktop" as a bare word (not as
    /// a path segment), When the review runs, Then it does not hit — the
    /// string-level scan only matches full path segments.
    #[test]
    fn should_not_flag_a_desktop_substring_in_prose() {
        let (_home, policy, _os_home) = home_fixture();
        for cmd in [
            "echo 'the Desktop folder is where files land'",
            "echo MyDesktop notes",
            "echo desktop-case-style",
        ] {
            let r = eval_dir(&policy, serde_json::json!({ "command": cmd }), cmd);
            assert!(
                matches!(r, PermissionPolicyResult::Pass),
                "prose mention must not hit the protected scan: '{cmd}' → {r:?}"
            );
        }
    }

    /// Given a `cd` segment written in the home-absolute expanded form
    /// (`cd <home>/Desktop`), When the directory review runs, Then it asks
    /// through the candidate-loop arm (not the command-text scan that
    /// plain-argument hits like `cp` exercise) with the protected-dir
    /// reason and the category directory as grant_dir.
    #[test]
    fn should_ask_when_a_cd_segment_targets_the_home_absolute_desktop() {
        // The workspace root must outlive the evaluation (a dropped root
        // canonicalizes to nothing and every classify degrades to Escape).
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Desktop")).unwrap();
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            Some(Arc::new(home.path().to_path_buf())),
        );
        let os_home = home.path().to_path_buf();
        let cmd = format!("cd {}/Desktop && ls", os_home.display());
        let r = eval_dir(&policy, serde_json::json!({ "command": &cmd }), &cmd);
        let PermissionPolicyResult::Ask {
            reason, grant_dir, ..
        } = r
        else {
            panic!("a home-absolute cd target must Ask, got {r:?}");
        };
        assert_eq!(grant_dir, Some(os_home.join("Desktop")));
        assert_eq!(reason.as_deref(), Some(PROTECTED_DIR_ASK_REASON));
    }

    /// Given a lowercase `~/desktop` spelling, When the review asks, Then
    /// the grant_dir carries the category constant's spelling
    /// (`<home>/Desktop`), not the input's original casing — a grant
    /// recorded from any casing must cover every casing of the category,
    /// on case-sensitive and case-insensitive filesystems alike.
    #[test]
    fn should_normalize_the_grant_dir_to_the_category_spelling_for_a_lowercase_hit() {
        let (_home, policy, os_home) = home_fixture();
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "ls ~/desktop" }),
            "ls ~/desktop",
        );
        let PermissionPolicyResult::Ask { grant_dir, .. } = r else {
            panic!("a lowercase protected target must Ask, got {r:?}");
        };
        assert_eq!(
            grant_dir,
            Some(os_home.join("Desktop")),
            "the grant must use the category spelling, not the input's"
        );
    }

    /// Given the session granted the Desktop category through the
    /// lowercase spelling's ask, When the same category is hit again — in
    /// the lowercase and in the canonical casing — Then the review does not
    /// re-ask: on a case-insensitive filesystem (macOS, the TCC-motivated
    /// host) one grant covers every casing of the category. On
    /// case-sensitive hosts the canonicalize of a non-canonical spelling
    /// never matches the granted base, so the non-canonical casing
    /// re-asks — the conservative direction (an extra ask, never a miss).
    #[cfg(target_os = "macos")]
    #[test]
    fn should_not_re_ask_for_either_casing_after_a_lowercase_category_grant() {
        let (root, _outside, _f) = outside_file_fixture();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Desktop")).unwrap();
        let paths = Arc::new(WorkspacePaths::new(root.path().into()));
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::clone(&paths)),
            Some(Arc::new(home.path().to_path_buf())),
        );
        let r = eval_dir(
            &policy,
            serde_json::json!({ "command": "ls ~/desktop" }),
            "ls ~/desktop",
        );
        let PermissionPolicyResult::Ask { grant_dir, .. } = r else {
            panic!("the first lowercase touch must Ask, got {r:?}");
        };
        // The user grants the directory the ask carried (session scope) —
        // the grant sink widens the shared sandbox, exactly what the
        // hooks.rs pipeline does.
        paths.add_additional(grant_dir.unwrap());
        for cmd in ["ls ~/desktop", "ls ~/Desktop"] {
            let r = eval_dir(&policy, serde_json::json!({ "command": cmd }), cmd);
            assert!(
                matches!(r, PermissionPolicyResult::Pass),
                "a granted category must not re-ask for '{cmd}', got {r:?}"
            );
        }
    }

    /// Given a home directory and its protected category spelled in any
    /// equivalent form (native backslash, mixed, MSYS drive form,
    /// case-folded), When the spelling is folded, Then all forms map to the
    /// same folded spine (US-PG2). The matcher is pure string work, so the
    /// matrix runs on every host.
    #[test]
    fn should_match_every_equivalent_spelling_when_folding_protected_paths() {
        let cases = [
            (r"C:\Users\me\Desktop", "c:/users/me/desktop"),
            ("C:/Users/me/Desktop", "c:/users/me/desktop"),
            (r"c:\users\me\desktop", "c:/users/me/desktop"),
            (r"C:\Users\me\Desktop\x.txt", "c:/users/me/desktop/x.txt"),
            ("/c/Users/me/Desktop", "c:/users/me/desktop"),
        ];
        for (spelling, expected) in cases {
            assert_eq!(
                fold_path_spelling(spelling),
                expected,
                "spelling: {spelling}"
            );
        }
    }

    /// Given a command token naming the home-absolute expanded form with a
    /// different separator/case than the OS home, When the protected scan
    /// runs, Then it hits the category all the same (US-PG2).
    #[test]
    fn should_hit_the_protected_category_regardless_of_home_spelling_when_scanning() {
        let (_home, policy, os_home) = home_fixture();
        let home_folded = fold_path_spelling(&os_home.to_string_lossy());
        // Synthesize a Windows-style spelling of <home>/Desktop: swapped
        // separators and upper-case. The blanket `/`→`\` swap also turns a
        // drive-less home's leading `/` into `\`, so on such hosts the
        // token is a drive-relative Windows spelling (`\var\...\DESKTOP\x`,
        // root of the current drive), not the same directory spelled
        // differently — `fold_path_spelling` folds it back onto the same
        // spine either way.
        let equivalent = format!("{}/DESKTOP/x", home_folded).replace('/', "\\");
        let hit = policy.protected_hit_in_command_text(&format!("cp a {equivalent}"));
        assert!(hit.is_some(), "equivalent spelling must hit: {equivalent}");
    }

    /// Given the home-absolute expanded form whose case differs from the
    /// OS home, When the category is resolved, Then the canonical category
    /// spelling (not the command's casing) is returned as the grant target
    /// (US-PG2 grant-equivalence).
    #[test]
    fn should_return_the_canonical_category_spelling_when_resolving_a_hit() {
        let (_home, policy, os_home) = home_fixture();
        let hit = policy.protected_hit_in_command_text("cp a ~/desktop/x");
        let (_, category) = hit.expect("case-folded head must hit");
        assert_eq!(category, os_home.join("Desktop"));
    }

    /// Given the home's `Desktop` redirected outside the home (a symlink
    /// to a second tempdir) and a command spelling that resolved location
    /// as a plain argument, When the protected scan runs, Then it hits and
    /// carries the home category dir as the grant target — the scan's
    /// entry filter admits resolved-location spellings (US-PG2 b3).
    #[cfg(unix)]
    #[test]
    fn should_hit_the_protected_category_when_the_command_spells_the_redirected_location() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path().join("Desktop")).unwrap();
        let policy = BashExecutionDirectoryAskPolicy::new(
            Some(Arc::new(WorkspacePaths::new(root.path().into()))),
            Some(Arc::new(home.path().to_path_buf())),
        );
        // Spell the location's resolved (canonical) form — the same
        // spelling Route 3 matches against (on macOS this is the
        // `/private/var/...` alias form of the tempdir).
        let resolved = outside.path().canonicalize().unwrap();
        let cmd = format!("cp x {}/y", resolved.display());
        let (expanded, category) = policy
            .protected_hit_in_command_text(&cmd)
            .expect("a redirected-location spelling must hit");
        assert_eq!(
            category,
            home.path().join("Desktop"),
            "the grant target is the home category, not the redirect"
        );
        assert_eq!(expanded, PathBuf::from(format!("{}/y", resolved.display())));
    }

    /// Given a home carrying a drive (`C:\Users\me`) and command tokens in
    /// the drive-less equivalent spellings (`\Users\me\Desktop\x`,
    /// `/Users/me/Desktop/x`), When the protected scan runs, Then both hit
    /// with the category as grant target, while a token whose drive
    /// mismatches the home's (`D:\Users\me\Desktop`) does not (US-PG2 b1
    /// anchor-drive mirror).
    #[test]
    fn should_hit_a_drive_less_home_spelling_but_not_a_mismatched_drive_when_scanning() {
        let os_home: Arc<PathBuf> = Arc::new(PathBuf::from(r"C:\Users\me"));
        let policy = BashExecutionDirectoryAskPolicy::new(None, Some(Arc::clone(&os_home)));
        for token in [r"\Users\me\Desktop\x", "/Users/me/Desktop/x"] {
            let (_, category) = policy
                .protected_hit_in_command_text(&format!("cp a {token}"))
                .unwrap_or_else(|| panic!("drive-less spelling must hit: {token}"));
            assert_eq!(
                category,
                os_home.join("Desktop"),
                "grant target for {token}"
            );
        }
        let hit = policy.protected_hit_in_command_text(r"cp a D:\Users\me\Desktop");
        assert!(
            hit.is_none(),
            "a mismatched drive must not hit, got {hit:?}"
        );
    }

    /// Given a Windows protected system category (System32 / Program
    /// Files), When a command touches it in any equivalent spelling, Then
    /// the protected hit fires with the category as grant target (US-PG2;
    /// UAC correspondence verified on Windows hosts later per PG-ADR-8).
    #[test]
    fn should_hit_the_windows_system_categories_when_scanning() {
        for (spelling, category) in [
            (
                r"C:\Windows\System32\drivers\etc\hosts",
                "c:/windows/system32",
            ),
            ("C:/Windows/System32/x", "c:/windows/system32"),
            ("/c/Windows/System32/x", "c:/windows/system32"),
            (r"c:\program files\app\x", "c:/program files"),
        ] {
            // Quoted: a spaced category (`Program Files`) only reaches the
            // scanner as one token when the shell spelling quotes it —
            // quote-aware tokenization strips the quotes back off.
            let hit = protected_system_hit_in_text(&format!("cp a \"{spelling}\""));
            let (expanded, grant) =
                hit.unwrap_or_else(|| panic!("system category must hit: {spelling}"));
            assert_eq!(
                expanded,
                PathBuf::from(spelling),
                "the touched token survives as the expanded target for {spelling}"
            );
            assert_eq!(
                grant,
                PathBuf::from(category),
                "grant target for {spelling}"
            );
        }
        // Bare unquoted spelling (no spaces): the most common shell form
        // reaches the scanner as a single plain whitespace token.
        let (bare, bare_grant) = protected_system_hit_in_text(r"cp a C:\Windows\System32\x")
            .expect("the bare unquoted spelling must hit");
        assert_eq!(bare, PathBuf::from(r"C:\Windows\System32\x"));
        assert_eq!(bare_grant, PathBuf::from("c:/windows/system32"));
        // Segment-boundary: the bare category matches, a longer sibling
        // segment never does.
        let (_, exact_grant) = protected_system_hit_in_text(r#"cp a "C:\Windows\System32""#)
            .expect("the bare category must hit");
        assert_eq!(exact_grant, PathBuf::from("c:/windows/system32"));
        assert!(
            protected_system_hit_in_text(r#"cp a "c:\windows\system32x""#).is_none(),
            "a longer sibling segment must not hit"
        );
        assert!(protected_system_hit_in_text("cp a /usr/share/doc/x").is_none());
    }

    /// Given a command whose plain argument spells a Windows system
    /// category, When the protected scan runs through the policy's
    /// command-text entry, Then the hit fires with the system category as
    /// grant target; and when the same command also touches a home
    /// category, the home hit wins — the system scan is only the second
    /// pass (US-PG2 b2).
    #[test]
    fn should_hit_a_system_category_spelling_in_the_command_text_with_the_home_hit_taking_precedence()
     {
        let (_home, policy, os_home) = home_fixture();
        let (expanded, grant) = policy
            .protected_hit_in_command_text(r#"cp a "C:\Windows\System32\x""#)
            .expect("a system-category spelling must hit through the command-text scan");
        assert_eq!(expanded, PathBuf::from(r"C:\Windows\System32\x"));
        assert_eq!(grant, PathBuf::from("c:/windows/system32"));
        // Home precedence: a command carrying both a home category and a
        // system category returns the home one whichever comes first in
        // the text — the system pass only runs when the home pass missed.
        for cmd in [
            r#"cp a ~/desktop/x "C:\Windows\System32\x""#,
            r#"cp a "C:\Windows\System32\x" ~/desktop/x"#,
        ] {
            let (_, category) = policy
                .protected_hit_in_command_text(cmd)
                .expect("the home category must hit");
            assert_eq!(
                category,
                os_home.join("Desktop"),
                "the home hit must take precedence for {cmd}"
            );
        }
    }
}
