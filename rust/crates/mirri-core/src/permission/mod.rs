//! Permission gate and policy chain.
//!
//! The permission system evaluates an ordered chain of policies for every tool
//! call. The first policy that returns a non-`Pass` result wins. This mirrors
//! the TypeScript `PermissionManager` with its 22-policy chain.
//!
//! Three permission modes control the overall behavior:
//! - [`PermissionMode::Manual`] — ask the user for anything not explicitly
//!   allowed or denied.
//! - [`PermissionMode::Yolo`] — approve everything (unless explicitly denied).
//! - [`PermissionMode::Auto`] — approve everything except `AskUserQuestion`
//!   (which is denied).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::cancel::CancelToken;
use crate::hook_engine::{HookEngine, HookEventType, PermissionResultOutcome};
use crate::hooks::AuthorizeToolResult;
use crate::plan::PlanManager;
use crate::session::approval_payload::{ApprovalHint, NonEmptyString};
use crate::tool::{ToolAccess, ToolInputDisplay};

pub mod command_facet;
mod policies;
mod rule_match;

pub use policies::OUTSIDE_SANDBOX_DENIAL_CONTRACT;
pub use rule_match::{ParsedPattern, match_permission_rule, parse_pattern};

// ---------------------------------------------------------------------------
// Core types
// ---------------------------------------------------------------------------

/// Permission mode — controls how the policy chain treats undecided calls.
///
/// Serialized as lowercase strings (`"manual"`, `"yolo"`, `"auto"`) so agent
/// profiles and TOML config files can reference modes by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum PermissionMode {
    /// Ask the user for anything not explicitly allowed or denied.
    #[default]
    Manual,
    /// Approve everything unless explicitly denied.
    Yolo,
    /// Approve everything except `AskUserQuestion` (which is denied).
    Auto,
}

/// Rule decision — what a configured rule says about a tool call.
///
/// Serialized as lowercase strings (`"allow"`, `"deny"`, `"ask"`) so TOML
/// `[[permission.rules]]` tables can reference decisions by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleDecision {
    Allow,
    Deny,
    Ask,
}

/// Rule scope — provenance of a rule, for display and override semantics.
///
/// Serialized as kebab-case strings (`"turn-override"`, `"session-runtime"`,
/// `"project"`, `"user"`) matching the TypeScript schema, so TOML
/// `[[permission.rules]]` tables (and any JSON config) can reference scopes by
/// name. Defaults to [`RuleScope::User`] when omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum RuleScope {
    /// Set for the current turn only (highest user-level priority).
    TurnOverride,
    /// Recorded at runtime via "approve for session".
    SessionRuntime,
    /// From project-level configuration.
    Project,
    /// From user-level configuration.
    #[default]
    User,
}

/// A permission rule.
///
/// Deserializable from TOML `[[permission.rules]]` tables in the user's
/// `config.toml` (see [`crate::config::PermissionConfig`]).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PermissionRule {
    pub decision: RuleDecision,
    /// Defaults to [`RuleScope::User`] when omitted, matching TypeScript
    /// behavior where a rule without an explicit scope is user-level.
    #[serde(default)]
    pub scope: RuleScope,
    pub pattern: String,
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Shared state consulted by policies
// ---------------------------------------------------------------------------

/// Session-scoped collaboration-mode flag.
///
/// Collaboration mode is entered/exited by the host (`collaboration.enter`
/// / `collaboration.exit` wire ops). While active, the 7 `Collaboration*`
/// builtin tools are exposed to the LLM (the host-side handlers toggle
/// them through [`crate::tool_registry::ToolManager::set_builtin_tool_enabled`]);
/// this flag mirrors the state for the `session.status` read face. Like
/// the swarm-mode state ([`crate::swarm::SwarmModeService`]) it is
/// session-scoped and not persisted — unlike
/// swarm mode, no permission policy consults it.
///
/// The flag is an `AtomicBool` so it can be shared across agents and async
/// tasks without a lock.
#[derive(Default)]
pub struct CollaborationModeState {
    active: AtomicBool,
}

impl CollaborationModeState {
    /// Create a state with collaboration mode inactive.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enter collaboration mode.
    pub fn enter(&self) {
        self.active.store(true, Ordering::SeqCst);
        tracing::debug!("collaboration mode entered");
    }

    /// Exit collaboration mode.
    pub fn exit(&self) {
        self.active.store(false, Ordering::SeqCst);
        tracing::debug!("collaboration mode exited");
    }

    /// Whether collaboration mode is currently active.
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for CollaborationModeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollaborationModeState")
            .field("active", &self.is_active())
            .finish()
    }
}

/// Session-scoped, cross-agent shared approval set ("approve for session"
/// memory, SDR-003 / D-07). The patterns live behind a
/// `Mutex<HashSet<String>>` and the store is shared as an `Arc` so every
/// agent of one session can hold the same instance: the session creates the
/// store and hands it to each agent's [`PermissionManager`].
#[derive(Debug, Default)]
pub struct SessionApprovals {
    patterns: Mutex<HashSet<String>>,
}

impl SessionApprovals {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Memorize one approved pattern.
    pub fn record(&self, pattern: String) {
        self.patterns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pattern);
    }

    /// The memorized patterns, in unspecified order.
    pub fn patterns(&self) -> Vec<String> {
        self.patterns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// Services that policies depending on engine state consult.
///
/// Each field is optional: when a service is absent the depending policy
/// passes (no opinion). [`PermissionManager::new`] and
/// [`PermissionManager::with_parent`] build the default policy chain with no
/// services (usable for tests); [`PermissionManager::with_services`] wires
/// the live session services (see `AgentScope`).
#[derive(Debug, Clone, Default)]
pub struct PermissionServices {
    /// External-command hook engine that feeds the observation-only
    /// `PermissionResult` fire from
    /// [`before_tool_call`](PermissionManager::before_tool_call).
    pub hook_engine: Option<Arc<HookEngine>>,
    /// Plan-mode state consulted by `PlanModeGuardDenyPolicy`.
    pub plan: Option<Arc<PlanManager>>,
    /// Swarm-mode state consulted by the two swarm policies
    /// ([`crate::swarm::SwarmModeService`] behind a session-shared mutex).
    pub swarm_mode: Option<Arc<Mutex<crate::swarm::SwarmModeService>>>,
    /// The session's workspace sandbox (root + additional dirs), consulted by
    /// `WorkspaceBoundaryPolicy` to classify tool paths. The session scope
    /// injects the same `Arc` the file tools hold (plan
    /// 2026-10-10-sandbox-path-permission, D2); `None` disables boundary
    /// evaluation (policies pass, legacy behavior preserved).
    pub workspace_paths: Option<Arc<crate::tools::WorkspacePaths>>,
    /// The OS user home directory (US-BH11 / B-ADR-17), consulted by
    /// `BashExecutionDirectoryAskPolicy` to expand `~`-rooted targets and
    /// detect protected home directories (`~/Desktop`, `~/Documents`,
    /// `~/Downloads`). The session scope injects `mirri_os::os_home_dir()`
    /// — the user's home, NOT the product data home. `None` (legacy
    /// hosts, tests) skips the classification: `~`-prefixed candidates
    /// keep the legacy silent skip.
    pub os_home: Option<Arc<PathBuf>>,
}

// ---------------------------------------------------------------------------
// Policy trait and context
// ---------------------------------------------------------------------------

/// The permission policy trait.
///
/// Each policy examines the context and returns [`PermissionPolicyResult`].
/// [`PermissionPolicyResult::Pass`] means "no opinion — ask the next policy".
pub trait PermissionPolicy: Send + Sync {
    fn name(&self) -> &str;
    fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult;
}

/// Where the current turn was initiated from (stage-1 batch-1, S4 /
/// ADR-001) — the plumb-through that lets the policy chain tell a
/// cron-fired turn apart from an interactive one.
///
/// An additive pipeline: policies that do not read the field behave
/// exactly as before. `Clone` only (the `Cron` variant carries a
/// `task_id` `String`; copy would need an allocation anyway and this
/// context is built once per tool call — performance-insensitive).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum TurnOriginContext {
    /// A user-initiated (interactive) turn — the default for every
    /// existing flow.
    #[default]
    Interactive,
    /// A turn injected by a cron task firing.
    ///
    /// - `reject_asks` — the task's permission mode expands to the legacy
    ///   ask-deny posture: an ask is rejected with a reroute receipt
    ///   BEFORE any wait (ADR-002). Batch 2 (A4): only pre-batch-2 records
    ///   carry that posture; `manual` tasks instead leave the ask pending
    ///   in the execution session's approval channel (A13), and `yolo`
    ///   tasks never reach an ask at all.
    /// - `readonly` — the retired read-only option's record (still
    ///   enforced for old rows).
    /// - `workspace` — `true` = a WORKSPACE task run (the execution-session
    ///   shape: nobody watches that session's chat); `false` = a session
    ///   timer's fire (the user is in that session). Batch 2 (A4);
    ///   ADR-021 folded the former `unattended` bit into this field (they
    ///   were always equal in production).
    Cron {
        #[allow(clippy::struct_field_names)]
        readonly: bool,
        /// See the variant docs.
        reject_asks: bool,
        workspace: bool,
        task_id: String,
    },
}

/// Context for policy evaluation.
pub struct PermissionPolicyContext<'a> {
    pub tool_name: &'a str,
    pub tool_call_id: &'a str,
    pub args: &'a serde_json::Value,
    pub approval_rule: &'a str,
    pub display: &'a ToolInputDisplay,
    pub accesses: &'a [ToolAccess],
    pub mode: PermissionMode,
    pub rules: &'a [PermissionRule],
    pub session_approvals: &'a HashSet<String>,
    pub cancel: &'a CancelToken,
    /// Pre-resolved network classification for FetchURL calls (ADR-010),
    /// populated by the turn-flow authorize path; `None` for every other
    /// tool or when DNS resolution failed (policies then Pass — the
    /// provider-layer enforcement still refuses private targets).
    pub net_class: Option<(crate::tools::net_class::NetClass, Vec<std::net::IpAddr>)>,
    /// The turn's origin (ADR-001 / S4): `Interactive` for user turns,
    /// `Cron { .. }` for cron-fired turns. Injected by
    /// the turn-flow authorize path from the flow's `turn_origin` slot
    /// (the same plumb-through pattern `net_class` uses). Policies that
    /// do not read it are unaffected.
    pub turn_origin: crate::permission::TurnOriginContext,
    /// The raw command text of a shell tool call, `None` for every other
    /// tool. Policies match parameterized rules against this instead of
    /// parsing `args` themselves.
    pub command_text: Option<&'a str>,
}

/// Policy evaluation result.
#[derive(Debug, Clone)]
pub enum PermissionPolicyResult {
    /// Approve the tool call.
    Approve { reason: Option<String> },
    /// Deny the tool call.
    Deny {
        reason: Option<String>,
        message: Option<String>,
    },
    /// Ask the user for approval.
    ///
    /// `grant_dir` is present when the ask is about an outside-sandbox path
    /// and carries the directory a positive answer would authorize (Task 3
    /// consumes it for once/session/persist scope semantics). All other asks
    /// leave it `None`.
    Ask {
        reason: Option<String>,
        grant_dir: Option<PathBuf>,
        /// A user-facing fact the parameters alone cannot reveal
        /// (SDR-009 decision 4 / ADR-012 decision 2): only the two legal
        /// kinds are constructible, so a policy identifier can never ride
        /// the approval card. The vast majority of asks carry `None`.
        hint: Option<ApprovalHint>,
        /// Headless/no-approver translation must REJECT, not auto-approve
        /// (SDR-007 d: no user present ⇒ no private-network fetch).
        deny_when_unattended: bool,
        /// No translation path may auto-approve this ask (stage-2 B1 /
        /// ADR-013 e): a `never_auto_approve` ask — the cron propose
        /// channel's approval — must be checked BEFORE the headless
        /// auto-approve branch and every mode-based auto-approval; the
        /// outcome is always presented (wait) or rejected, never
        /// `Approved`. Defaults to `false` (ordinary asks are unaffected).
        never_auto_approve: bool,
    },
    /// No opinion — fall through to next policy.
    Pass,
}

// ---------------------------------------------------------------------------
// PermissionManager
// ---------------------------------------------------------------------------

/// The unified cron ask-deny receipt (ADR-002 / SDR-002 D.2, stage-1
/// batch-1 S6; ADR-021 renamed it off the retired `unattended` concept):
/// every `Ask` landing on a workspace cron run carrying the legacy
/// ask-deny posture — reverse-RPC path and headless/sync path alike — is
/// rejected with THIS text, so the model always receives the same reroute
/// guidance. The receipt is a tool failure, never a turn failure: the turn
/// continues and the model reroutes in the same turn.
pub const CRON_ASK_DENY_MESSAGE: &str = "该定时任务运行声明了「问询即拒」（旧记录姿态），需要用户问询的操作不可用\
（该操作需要审批而当前运行的记录声明了问询即拒）。请改用不需要用户问询的方式完成该步骤，\
或请用户调整任务的权限模式后重新运行，或放弃该步骤并在回执中说明。";

/// The unified ReadOnly write-class refusal (ADR-015 / stage-2 D-M2): a
/// read-only-postured cron turn refuses every tool that does not declare
/// the read-only capability category. Same receipt family as
/// [`CRON_ASK_DENY_MESSAGE`] — a tool failure the model can reroute
/// around in the same turn, never a turn failure.
pub const READONLY_TOOL_DENY_MESSAGE: &str = "本任务处于只读观察模式，写类操作不可用\
（该工具不属于只读能力类别）。请改用只读工具（Read / Grep / Glob 等）完成该步骤，\
或放弃该步骤并在回执中说明。";

/// The permission manager — owns the policy chain and rule store.
///
/// Session agents (main, subagents, swarm members) are built by
/// [`SessionScope::create_agent`](crate::scope::SessionScope::create_agent)
/// over the session's shared [`SessionApprovals`] store and stamped with the
/// session's user-level rules. The [`with_parent`](Self::with_parent) link is
/// the direct-construction path kept for tests: a child that inherits the
/// parent's rules and (read-side) approvals without a shared store.
///
/// The `headless` flag controls how `Ask` results from the policy chain are
/// translated by [`before_tool_call`](Self::before_tool_call):
/// - `headless == true` (no UI/user to answer approval prompts): `Ask` →
///   `Approved` (programmatic mode — the host is expected to have its own
///   approval flow or has opted into auto-approval).
/// - `headless == false` (default, safe): `Ask` → `Blocked` with an
///   explanatory reason, preventing silent auto-approval of tools that
///   require user confirmation.
pub struct PermissionManager {
    /// Current permission mode.
    ///
    /// Behind an `RwLock` so the mode can change at runtime through a shared
    /// `Arc<PermissionManager>` (e.g. the `agent.setPermission` RPC) while
    /// policy evaluation keeps reading it through `&self`. The lock is held
    /// only for the duration of a copy of the `Copy` mode value, never across
    /// an await point.
    mode: RwLock<PermissionMode>,
    /// Precomputed `effective_rules` (own + parent's), computed at
    /// construction and swapped wholesale by [`set_rules`](Self::set_rules).
    /// Behind an `RwLock<Arc<…>>` so a runtime rule push (user-config
    /// hot-reload / RPC CRUD) can replace the set through `&self` while
    /// policy evaluation keeps cloning the `Arc` — the write lock is held
    /// only for the pointer swap, never across an await.
    effective_rules_cache: RwLock<Arc<[PermissionRule]>>,
    policies: Vec<Box<dyn PermissionPolicy>>,
    /// Session approvals ("approve for session" decisions), shared across
    /// every agent of the session (SDR-003). Managers built by
    /// [`with_shared_approvals`](Self::with_shared_approvals) receive the
    /// session's store; the default constructors self-own one so standalone
    /// managers keep working. A [`with_parent`](Self::with_parent)-built
    /// child (the direct-construction test path) additionally aggregates its
    /// parent's approvals on read.
    session_approvals: Arc<SessionApprovals>,
    parent: Option<Arc<PermissionManager>>,
    headless: bool,
    /// External-command hook engine used to fire post-decision
    /// `PermissionResult` hooks from [`before_tool_call`](Self::before_tool_call).
    /// Wired from [`PermissionServices::hook_engine`]; `None` disables the
    /// fire (e.g. standalone managers built without services).
    hook_engine: Option<Arc<HookEngine>>,
}

impl PermissionManager {
    /// Create a new manager with the given mode and rules.
    ///
    /// The default policy chain is created without engine services (see
    /// [`PermissionServices`]) — session-dependent policies (plan mode,
    /// hooks, swarm mode) pass. Use [`with_services`](Self::with_services) to
    /// wire live services.
    ///
    /// Defaults to `headless: false` (the safe default — `Ask` results are
    /// blocked rather than silently approved).
    pub fn new(mode: PermissionMode, rules: Vec<PermissionRule>) -> Self {
        Self::with_services(mode, rules, PermissionServices::default())
    }

    /// Create a new manager with the given mode, rules, and engine services.
    ///
    /// The services are consulted by the session-dependent policies:
    /// `policies::PlanModeGuardDenyPolicy` (plan mode) and the two swarm
    /// policies (swarm mode). The hook engine feeds the observation-only
    /// `PermissionResult` fire from
    /// [`before_tool_call`](Self::before_tool_call) — it is not a policy
    /// input (v2 parity: hooks never gate permission decisions).
    ///
    /// Defaults to `headless: false` (the safe default — `Ask` results are
    /// blocked rather than silently approved).
    pub fn with_services(
        mode: PermissionMode,
        rules: Vec<PermissionRule>,
        services: PermissionServices,
    ) -> Self {
        Self::with_shared_approvals(mode, rules, services, Arc::new(SessionApprovals::new()))
    }

    /// Create a manager whose session approvals live in `store` — shared
    /// across every manager handed the same `Arc` (SDR-003 cross-agent
    /// session approvals). The session scope creates one store per session
    /// and injects it into every agent's manager, so a session-scoped
    /// approval recorded through one agent is visible to all of them.
    pub fn with_shared_approvals(
        mode: PermissionMode,
        rules: Vec<PermissionRule>,
        services: PermissionServices,
        store: Arc<SessionApprovals>,
    ) -> Self {
        let effective = rules.iter().cloned().collect::<Arc<[PermissionRule]>>();
        Self {
            mode: RwLock::new(mode),
            effective_rules_cache: RwLock::new(effective),
            policies: create_default_policies(&services),
            session_approvals: store,
            parent: None,
            headless: false,
            hook_engine: services.hook_engine.clone(),
        }
    }

    /// Create a child manager that inherits from `parent`.
    ///
    /// The child inherits the parent's `headless` setting. The child's policy
    /// chain is built without engine services.
    pub fn with_parent(
        mode: PermissionMode,
        rules: Vec<PermissionRule>,
        parent: Arc<PermissionManager>,
    ) -> Self {
        let headless = parent.headless;
        let parent_rules = parent.effective_rules();
        let mut effective: Vec<PermissionRule> = rules.to_vec();
        effective.extend(parent_rules.iter().cloned());
        Self {
            mode: RwLock::new(mode),
            effective_rules_cache: RwLock::new(effective.into()),
            policies: create_default_policies(&PermissionServices::default()),
            session_approvals: Arc::new(SessionApprovals::new()),
            parent: Some(parent),
            headless,
            hook_engine: None,
        }
    }

    /// Set the headless flag.
    ///
    /// When `true`, `Ask` results from the policy chain are translated to
    /// `Approved` by [`before_tool_call`](Self::before_tool_call) (suitable for
    /// programmatic/headless mode where no user is available to answer
    /// approval prompts). When `false` (default), `Ask` results are blocked.
    pub fn set_headless(&mut self, headless: bool) {
        self.headless = headless;
    }

    /// Whether this manager is in headless mode.
    pub fn is_headless(&self) -> bool {
        self.headless
    }

    /// Current permission mode (own, not inherited).
    pub fn mode(&self) -> PermissionMode {
        *self.mode.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Set the permission mode.
    ///
    /// Takes `&self` (not `&mut self`) so the mode can be changed at runtime
    /// through a shared `Arc<PermissionManager>` — e.g. the
    /// `agent.setPermission` RPC, or
    /// [`SessionManager::resume_session`](crate::session::SessionManager::resume_session)
    /// restoring the mode from a replayed wire log. Changing the mode at
    /// runtime is safe — it only affects subsequent policy evaluations;
    /// in-flight evaluations are not affected because the policy chain reads
    /// the mode at evaluation time.
    pub fn set_mode(&self, mode: PermissionMode) {
        *self.mode.write().unwrap_or_else(|e| e.into_inner()) = mode;
    }

    /// Effective rules: own rules followed by parent's effective rules.
    ///
    /// Returns a cheaply-cloned `Arc<[PermissionRule]>` — the set is swapped
    /// wholesale by [`set_rules`](Self::set_rules), so this stays O(1).
    pub fn effective_rules(&self) -> Arc<[PermissionRule]> {
        Arc::clone(
            &self
                .effective_rules_cache
                .read()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Replace the effective rule set at runtime (user-config rules
    /// hot-reload / RPC CRUD push, D-34).
    ///
    /// Takes `&self` — the cache lives behind an `RwLock` and the swap only
    /// replaces the `Arc` pointer. In-flight evaluations are unaffected:
    /// they already hold their own `Arc` clone. A manager with a parent
    /// recomputes the merge so the parent's rules stay included.
    pub fn set_rules(&self, rules: Vec<PermissionRule>) {
        let mut effective = rules;
        if let Some(parent) = &self.parent {
            let parent_rules = parent.effective_rules();
            effective.extend(parent_rules.iter().cloned());
        }
        *self
            .effective_rules_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = effective.into();
    }

    /// Effective mode: own mode.
    pub fn effective_mode(&self) -> PermissionMode {
        self.mode()
    }

    /// All session approvals: own store's plus parent's (deduplicated).
    pub fn all_session_approvals(&self) -> Vec<String> {
        let mut all = self.session_approvals.patterns();
        if let Some(parent) = &self.parent {
            all.extend(parent.all_session_approvals());
        }
        all
    }

    /// Record a session approval ("approve for session").
    ///
    /// Takes `&self` (interior mutability) so the turn flow's shared
    /// `Arc<PermissionManager>` can record the approval when a user
    /// approves a tool for the session, and a resume can restore replayed
    /// approvals — the write lands in the session-shared
    /// [`SessionApprovals`] store, so every agent of the session sees it.
    pub fn record_approval(&self, pattern: String) {
        self.session_approvals.record(pattern);
    }

    /// Evaluate all policies in order. First non-`Pass` result wins.
    pub fn evaluate(&self, ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
        for policy in &self.policies {
            let result = policy.evaluate(ctx);
            match result {
                PermissionPolicyResult::Pass => continue,
                _ => return result,
            }
        }
        // Fallback — FallbackAskPolicy is always last, so this is unreachable
        // in practice, but we return Ask for safety.
        PermissionPolicyResult::Ask {
            reason: Some("No policy decided".into()),
            grant_dir: None,
            hint: None,
            deny_when_unattended: false,
            never_auto_approve: false,
        }
    }

    /// Evaluate and translate to [`AuthorizeToolResult`] (for the
    /// [`LoopHooks`](crate::hooks::LoopHooks) interface).
    ///
    /// When the policy chain returns `Ask`:
    /// - A `never_auto_approve` ask is never translated to `Approved`
    ///   (stage-2 B1): in headless mode it is blocked instead.
    /// - If `headless == true`: translates to `Approved` (programmatic mode —
    ///   the host is expected to have its own approval flow or has opted into
    ///   auto-approval).
    /// - If `headless == false` (default): translates to `Blocked` with the
    ///   reason `"approval required but no approval mechanism available"`,
    ///   preventing silent auto-approval of tools that require user
    ///   confirmation.
    pub fn before_tool_call(&self, ctx: &PermissionPolicyContext) -> AuthorizeToolResult {
        let result = match self.evaluate(ctx) {
            PermissionPolicyResult::Approve { .. } => {
                AuthorizeToolResult::Approved { metadata: None }
            }
            PermissionPolicyResult::Deny { message, .. } => AuthorizeToolResult::Blocked {
                reason: message.unwrap_or_else(|| "Permission denied".to_string()),
            },
            PermissionPolicyResult::Ask {
                deny_when_unattended,
                never_auto_approve,
                ..
            } => {
                // B1 (stage-2 §9.3 / ADR-013 e): a never-auto-approve ask is
                // intercepted BEFORE every auto-approval translation —
                // headless or not, no path may resolve it to `Approved`. A
                // headless caller (no approver) gets the same rejection the
                // disconnect window prescribes (wait-or-deny, never approve).
                if never_auto_approve && self.headless {
                    AuthorizeToolResult::Blocked {
                        reason: "该提议审批需要真实用户决策，任何自动应答路径都不可代批（headless 无审批面）。\
请等待用户通过审批面处理。"
                            .to_string(),
                    }
                } else if matches!(
                    ctx.turn_origin,
                    TurnOriginContext::Cron {
                        workspace: true,
                        reject_asks: true,
                        ..
                    }
                ) {
                    AuthorizeToolResult::Blocked {
                        reason: CRON_ASK_DENY_MESSAGE.to_string(),
                    }
                } else if deny_when_unattended {
                    // SDR-007 d: an ask that gates a private-network fetch
                    // must never be auto-approved — with no user present
                    // there is nobody to legitimately approve it, so it
                    // becomes a rejection in headless mode too.
                    AuthorizeToolResult::Blocked {
                        reason:
                            "private-network fetch requires user approval; no approver available in headless mode"
                                .to_string(),
                    }
                } else if self.headless {
                    AuthorizeToolResult::Approved { metadata: None }
                } else {
                    AuthorizeToolResult::Blocked {
                        reason: "approval required but no approval mechanism available".to_string(),
                    }
                }
            }
            PermissionPolicyResult::Pass => AuthorizeToolResult::Approved { metadata: None },
        };

        // Re-broadcast the decision as a `PermissionResult` external hook
        // (observation-only, fire-and-forget). The synchronous policy path has
        // no turn id, so the hook input carries `turn_id: 0`.
        self.fire_permission_result(ctx, &result);

        result
    }

    /// Fire the `PermissionResult` external hook for a decision made by
    /// [`before_tool_call`](Self::before_tool_call).
    ///
    /// `PermissionPolicy::evaluate` is synchronous but the hook engine is
    /// asynchronous; we bridge via the shared blocking runtime on a worker
    /// thread exactly like `PreToolCallHookPolicy`. The fire is fire-and-forget
    /// (an observation hook cannot block the already-made decision), so we
    /// never wait for the hook command here.
    fn fire_permission_result(&self, ctx: &PermissionPolicyContext, result: &AuthorizeToolResult) {
        let Some(engine) = &self.hook_engine else {
            return;
        };
        // Fast path: without PermissionResult hooks there is nothing to fire
        // (avoids spawning a worker thread per tool call).
        if engine
            .list_by_event(HookEventType::PermissionResult)
            .is_empty()
        {
            return;
        }
        let outcome = match result {
            AuthorizeToolResult::Approved { .. } => PermissionResultOutcome::Approved,
            AuthorizeToolResult::Blocked { reason } => PermissionResultOutcome::Rejected {
                feedback: reason.clone(),
            },
            // Synthetic results are not permission decisions.
            AuthorizeToolResult::Synthetic { .. } => return,
        };
        let input = crate::hook_engine::permission_result_input(
            0,
            ctx.tool_call_id,
            ctx.tool_name,
            &format!("execute {}", ctx.tool_name),
            &outcome,
        );
        let engine = Arc::clone(engine);
        std::thread::spawn(move || {
            let _ = crate::hook_engine::shared_blocking_runtime().block_on(engine.trigger(
                HookEventType::PermissionResult,
                input,
                &std::collections::HashMap::new(),
            ));
        });
    }
}

// ---------------------------------------------------------------------------
// Default policy chain
// ---------------------------------------------------------------------------

/// Create the default ordered policy chain (23 policies).
///
/// Order matters — the first non-`Pass` result wins. The `services` provide
/// optional engine state (plan mode, hooks, swarm mode) to the policies that
/// need it.
///
/// No hook policy lives here (v2 parity): the `PreToolUse` external hook
/// fires once at the tool-executor boundary
/// ([`TurnFlowHooks::prepare_tool_execution`](crate::turn_flow::TurnFlowHooks)),
/// and `PermissionRequest` / `PermissionResult` are observation-only events.
fn create_default_policies(services: &PermissionServices) -> Vec<Box<dyn PermissionPolicy>> {
    vec![
        // Review M1 (C2 / stage-2 B1 / ADR-013 e): the CreateScheduledTask
        // ask sits FIRST — before every deny/approve policy — because the
        // creation approval is structurally never-auto-approvable;
        // ordering it after the mode policies would let Auto/Yolo approve
        // it first.
        Box::new(policies::CreateScheduledTaskNeverAutoApprovePolicy),
        // M1 command fence (ADR-002): the directory-grant application sits
        // at the head next to the cron ask — a fence widening in yolo mode
        // must still reach the user, and an approval memory for the bare
        // tool name must never hand out a new directory. Auto mode is
        // denied here (the tool registers unconditionally; the policy
        // carries the mode gate).
        Box::new(policies::RequestDirectoryGrantAskPolicy),
        Box::new(policies::AgentSwarmExclusiveDenyPolicy::new(
            services.swarm_mode.clone(),
        )),
        Box::new(policies::AutoModeAskUserQuestionDenyPolicy),
        Box::new(policies::PlanModeGuardDenyPolicy::new(
            services.plan.clone(),
        )),
        Box::new(policies::UserConfiguredDenyPolicy::new(
            services.workspace_paths.clone(),
        )),
        // ADR-010: the private-network fetch gates sit ahead of the
        // auto/yolo approve policies — the user, not the mode, decides on a
        // private-network fetch, and no mode can approve a metadata endpoint.
        Box::new(policies::PrivateNetworkFetchDenyPolicy),
        Box::new(policies::PrivateNetworkFetchAskPolicy),
        // SDR-006 / S8: the cron budget gate sits after the private-network
        // gates and BEFORE the mode approvals — no permission mode can
        // silently approve an over-gate (or uncapped) cron creation.
        Box::new(policies::AgentCronBudgetGatePolicy),
        Box::new(policies::AutoModeApprovePolicy),
        // The Bash execution-directory review must run before any
        // approval-based auto-grant (session history, ask/allow rules):
        // a previously approved command re-run with an outside `cwd` or
        // `cd` target still needs the directory reviewed. It still precedes
        // WorkspaceBoundaryPolicy transitively.
        Box::new(policies::BashExecutionDirectoryAskPolicy::new(
            services.workspace_paths.clone(),
            services.os_home.clone(),
        )),
        Box::new(policies::SessionApprovalHistoryPolicy::new(
            services.workspace_paths.clone(),
        )),
        Box::new(policies::UserConfiguredAskPolicy::new(
            services.workspace_paths.clone(),
        )),
        Box::new(policies::UserConfiguredAllowPolicy::new(
            services.workspace_paths.clone(),
        )),
        Box::new(policies::ExitPlanModeReviewAskPolicy),
        Box::new(policies::GoalStartReviewAskPolicy),
        Box::new(policies::PlanModeToolApprovePolicy),
        Box::new(policies::SensitiveFileAccessAskPolicy),
        Box::new(policies::GitControlPathAccessAskPolicy),
        Box::new(policies::YoloModeApprovePolicy),
        Box::new(policies::SwarmModeAgentSwarmApprovePolicy::new(
            services.swarm_mode.clone(),
        )),
        // The boundary policy sits after the mode policies (Yolo/Auto already
        // decided) and before default-approve: an outside path must not be
        // silently approved by the Read/Grep/... default list (plan D2).
        Box::new(policies::WorkspaceBoundaryPolicy::new(
            services.workspace_paths.clone(),
        )),
        Box::new(policies::DefaultToolApprovePolicy),
        Box::new(policies::GitCwdWriteApprovePolicy),
        Box::new(policies::FallbackAskPolicy),
    ]
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::tools::net_class::NetClass;

    /// The owned inputs a policy context borrows from (built once per test,
    /// no leaks — the context borrows only within the test's scope).
    pub(super) struct CtxBundle {
        pub(super) args: serde_json::Value,
        pub(super) display: ToolInputDisplay,
        pub(super) cancel: CancelToken,
    }

    impl CtxBundle {
        pub(super) fn new() -> Self {
            Self {
                args: serde_json::Value::Null,
                display: ToolInputDisplay::Generic {
                    summary: crate::session::approval_payload::NonEmptyString::new("t")
                        .expect("literal summary is non-empty"),
                },
                cancel: CancelToken::new(),
            }
        }

        /// Build a policy context over the given borrowed inputs (the two
        /// set_rules tests differ only in `rules`/`tool_call_id`).
        fn ctx<'a>(
            &'a self,
            rules: &'a [PermissionRule],
            session_approvals: &'a HashSet<String>,
            tool_call_id: &'a str,
        ) -> PermissionPolicyContext<'a> {
            PermissionPolicyContext {
                tool_name: "Bash",
                tool_call_id,
                args: &self.args,
                approval_rule: "Bash",
                display: &self.display,
                accesses: &[],
                mode: PermissionMode::Manual,
                rules,
                session_approvals,
                cancel: &self.cancel,
                net_class: None,
                turn_origin: Default::default(),
                command_text: None,
            }
        }
    }

    fn user_rule(decision: RuleDecision, pattern: &str) -> PermissionRule {
        PermissionRule {
            decision,
            scope: RuleScope::User,
            pattern: pattern.to_string(),
            reason: None,
        }
    }

    /// Given a manager wired with the workspace sandbox whose session approved
    /// `Bash(ls)` (or whose allow rules cover `Bash(ls)`), when the same
    /// command is re-run with an explicit `cwd` outside the sandbox, then the
    /// chain asks with the execution-directory reason — the directory review
    /// runs before the session-approval and allow-rule policies, so an
    /// approval granted for the command text never covers an outside
    /// execution directory.
    #[test]
    fn should_ask_for_an_outside_cwd_even_when_the_command_was_already_approved() {
        for rules in [
            // session-approval memory form
            vec![],
            // user-configured allow-rule form
            vec![user_rule(RuleDecision::Allow, "Bash(ls)")],
        ] {
            let root = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let workspace_paths =
                Arc::new(crate::tools::WorkspacePaths::new(root.path().to_path_buf()));
            let manager = PermissionManager::with_services(
                PermissionMode::Manual,
                rules,
                PermissionServices {
                    workspace_paths: Some(workspace_paths),
                    ..Default::default()
                },
            );
            // The manager owns the rules; `evaluate` reads them from the
            // context, so the ctx must reference the same set (an empty slice
            // here would make the allow-rule arm a no-op).
            let ctx_rules = manager.effective_rules();
            let ctx_rules: &[PermissionRule] = &ctx_rules;
            manager.record_approval("Bash(ls)".to_string());
            let approvals: HashSet<String> = manager.all_session_approvals().into_iter().collect();
            let bundle = CtxBundle::new();
            let args = serde_json::json!({ "command": "ls", "cwd": outside.path() });
            let display = crate::tool::ToolInputDisplay::Command {
                command: "ls".to_string(),
                cwd: None,
                danger: None,
            };
            let ctx = PermissionPolicyContext {
                tool_name: "Bash",
                tool_call_id: "call-outside-cwd-ls",
                args: &args,
                approval_rule: "Bash(ls)",
                display: &display,
                accesses: &[],
                mode: PermissionMode::Manual,
                rules: ctx_rules,
                session_approvals: &approvals,
                cancel: &bundle.cancel,
                net_class: None,
                turn_origin: Default::default(),
                command_text: Some("ls"),
            };
            match manager.evaluate(&ctx) {
                PermissionPolicyResult::Ask { reason, .. } => {
                    assert_eq!(
                        reason.as_deref(),
                        Some("the execution directory is outside the workspace sandbox")
                    );
                }
                other => panic!("an approved command with an outside cwd must Ask, got {other:?}"),
            }
        }
    }

    /// Given a manager built with a deny rule, when set_rules swaps the rule
    /// set at runtime, then the same tool call evaluates to the new decision.
    #[test]
    fn should_evaluate_new_decision_when_set_rules_swaps_rules_at_runtime() {
        let manager = PermissionManager::new(
            PermissionMode::Manual,
            vec![user_rule(RuleDecision::Deny, "Bash")],
        );
        let approvals = HashSet::new();
        let bundle = CtxBundle::new();

        let deny_rules = manager.effective_rules();
        assert!(matches!(
            manager.evaluate(&bundle.ctx(&deny_rules, &approvals, "c1")),
            PermissionPolicyResult::Deny { .. }
        ));

        manager.set_rules(vec![user_rule(RuleDecision::Allow, "Bash")]);

        let allow_rules = manager.effective_rules();
        assert!(matches!(
            manager.evaluate(&bundle.ctx(&allow_rules, &approvals, "c2")),
            PermissionPolicyResult::Approve { .. }
        ));
    }

    /// Given a manager built in Manual mode, when set_mode swaps the mode at
    /// runtime, then mode() reports the new value — the live-read contract the
    /// authorize hook relies on (each tool call reads the mode at evaluation
    /// time; no snapshot, no restart needed).
    #[test]
    fn should_return_new_mode_when_set_mode_changes_it_at_runtime() {
        let manager = PermissionManager::new(PermissionMode::Manual, vec![]);
        assert_eq!(manager.mode(), PermissionMode::Manual);

        manager.set_mode(PermissionMode::Yolo);

        assert_eq!(manager.mode(), PermissionMode::Yolo);
    }

    /// Given two managers sharing one SessionApprovals store, when one records
    /// a session approval, then the other's all_session_approvals sees it
    /// (SDR-003: session-scoped approvals are session-wide, not per-agent).
    #[test]
    fn should_share_session_approvals_when_managers_share_one_store() {
        let store = Arc::new(SessionApprovals::new());
        let a = PermissionManager::with_shared_approvals(
            PermissionMode::Manual,
            Vec::new(),
            PermissionServices::default(),
            Arc::clone(&store),
        );
        let b = PermissionManager::with_shared_approvals(
            PermissionMode::Manual,
            Vec::new(),
            PermissionServices::default(),
            Arc::clone(&store),
        );
        a.record_approval("Bash".to_string());
        assert_eq!(b.all_session_approvals(), vec!["Bash".to_string()]);
    }

    // -----------------------------------------------------------------------
    // WorkspaceBoundaryPolicy chain wiring (plan 2026-10-10-sandbox-path-permission, D2):
    // outside-sandbox paths enter the permission chain; the mode policies
    // ahead of the boundary policy keep their first-wins semantics.
    // -----------------------------------------------------------------------

    /// A manager wired with a real workspace sandbox (root + an outside file),
    /// returning the manager, the canonical outside file, and its parent dir.
    /// The root `TempDir` is returned too so the sandbox root stays on disk
    /// for the whole test (dropping it would make classify fail).
    fn boundary_fixture(
        mode: PermissionMode,
        rules: Vec<PermissionRule>,
    ) -> (
        tempfile::TempDir,
        PermissionManager,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "s3cret").unwrap();
        let workspace_paths =
            Arc::new(crate::tools::WorkspacePaths::new(root.path().to_path_buf()));
        let manager = PermissionManager::with_services(
            mode,
            rules,
            PermissionServices {
                workspace_paths: Some(workspace_paths),
                ..Default::default()
            },
        );
        (
            root,
            manager,
            outside_file.canonicalize().unwrap(),
            outside.path().canonicalize().unwrap(),
        )
    }

    fn boundary_ctx<'a>(
        bundle: &'a CtxBundle,
        args: &'a serde_json::Value,
        mode: PermissionMode,
        approvals: &'a HashSet<String>,
    ) -> PermissionPolicyContext<'a> {
        PermissionPolicyContext {
            tool_name: "Read",
            tool_call_id: "call-outside-read",
            args,
            approval_rule: "Read",
            display: &bundle.display,
            accesses: &[],
            mode,
            rules: &[],
            session_approvals: approvals,
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin: Default::default(),
            command_text: None,
        }
    }

    /// Given a Manual-mode manager wired with the session's workspace sandbox,
    /// when the Read tool targets a clean absolute path outside the sandbox
    /// with no `path:` rule, then the chain asks the user with the outside
    /// reason and a grant_dir (the outside target's parent) — the boundary
    /// policy must win before DefaultToolApprovePolicy would approve Read.
    #[test]
    fn should_ask_with_grant_dir_when_manual_mode_reads_an_outside_path_and_no_rule_matches() {
        let (_root, manager, outside_file, outside_dir) =
            boundary_fixture(PermissionMode::Manual, vec![]);
        let args = serde_json::json!({ "path": outside_file });
        let bundle = CtxBundle::new();
        let approvals = HashSet::new();
        let ctx = boundary_ctx(&bundle, &args, PermissionMode::Manual, &approvals);

        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Ask {
                reason, grant_dir, ..
            } => {
                assert_eq!(
                    reason.as_deref(),
                    Some("the path is outside the workspace sandbox")
                );
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(outside_dir.as_path()),
                    "the grant_dir must be the outside file's parent directory"
                );
            }
            other => panic!("a Manual-mode outside read must Ask, got {other:?}"),
        }
    }

    /// Given a Yolo-mode manager wired with the workspace sandbox, when the
    /// Read tool targets an outside path, then the chain approves with the
    /// yolo-mode reason — `YoloModeApprovePolicy` (ahead of the boundary
    /// policy) wins first, so the boundary policy never asks in Yolo.
    #[test]
    fn should_approve_with_yolo_reason_when_yolo_mode_reads_an_outside_path() {
        let (_root, manager, outside_file, _) = boundary_fixture(PermissionMode::Yolo, vec![]);
        let args = serde_json::json!({ "path": outside_file });
        let bundle = CtxBundle::new();
        let approvals = HashSet::new();
        let ctx = boundary_ctx(&bundle, &args, PermissionMode::Yolo, &approvals);

        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Approve { reason } => {
                assert_eq!(reason.as_deref(), Some("yolo-mode"));
            }
            other => {
                panic!("a Yolo-mode outside read must approve via the yolo policy, got {other:?}")
            }
        }
    }

    /// Given an Auto-mode manager wired with the workspace sandbox, when the
    /// Read tool targets an outside path, then the chain approves with the
    /// auto-mode reason — `AutoModeApprovePolicy` (ahead of the boundary
    /// policy) wins first, so the boundary policy never asks in Auto.
    #[test]
    fn should_approve_with_auto_reason_when_auto_mode_reads_an_outside_path() {
        let (_root, manager, outside_file, _) = boundary_fixture(PermissionMode::Auto, vec![]);
        let args = serde_json::json!({ "path": outside_file });
        let bundle = CtxBundle::new();
        let approvals = HashSet::new();
        let ctx = boundary_ctx(&bundle, &args, PermissionMode::Auto, &approvals);

        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Approve { reason } => {
                assert_eq!(reason.as_deref(), Some("auto-mode"));
            }
            other => {
                panic!("an Auto-mode outside read must approve via the auto policy, got {other:?}")
            }
        }
    }

    /// Given a manager in any mode (Yolo shown — the most permissive) wired
    /// with the workspace sandbox, when the Read tool targets a sensitive
    /// file that also lies outside the sandbox, then the chain asks with the
    /// sensitive-file reason and NO grant_dir — the sensitive gate (position
    /// 12) precedes both `YoloModeApprovePolicy` and the boundary policy, so
    /// an outside `.env` never enters the directory-grant machinery.
    #[test]
    fn should_ask_without_a_grant_dir_when_a_sensitive_file_lies_outside_the_sandbox_even_in_yolo_mode()
     {
        for mode in [PermissionMode::Yolo, PermissionMode::Manual] {
            let root = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let env_file = outside.path().join(".env");
            std::fs::write(&env_file, "SECRET=1").unwrap();
            let workspace_paths =
                Arc::new(crate::tools::WorkspacePaths::new(root.path().to_path_buf()));
            let manager = PermissionManager::with_services(
                mode,
                Vec::new(),
                PermissionServices {
                    workspace_paths: Some(workspace_paths),
                    ..Default::default()
                },
            );
            let args = serde_json::json!({ "path": env_file });
            let bundle = CtxBundle::new();
            let approvals = HashSet::new();
            let accesses = [crate::tool::ToolAccess {
                kind: crate::tool::AccessKind::File,
                path: Some(env_file.to_string_lossy().into_owned()),
                operation: crate::tool::AccessOperation::Read,
            }];
            let ctx = PermissionPolicyContext {
                tool_name: "Read",
                tool_call_id: "call-outside-env-read",
                args: &args,
                approval_rule: "Read",
                display: &bundle.display,
                accesses: &accesses,
                mode,
                rules: &[],
                session_approvals: &approvals,
                cancel: &bundle.cancel,
                net_class: None,
                turn_origin: Default::default(),
                command_text: None,
            };
            match manager.evaluate(&ctx) {
                PermissionPolicyResult::Ask {
                    reason, grant_dir, ..
                } => {
                    assert_eq!(
                        reason.as_deref(),
                        Some("sensitive-file"),
                        "the sensitive gate must win over the boundary policy in {mode:?}"
                    );
                    assert!(
                        grant_dir.is_none(),
                        "a sensitive ask must never carry a grant dir (mode {mode:?})"
                    );
                }
                other => panic!("a sensitive outside read must Ask in {mode:?}, got {other:?}"),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Private-network fetch gating (ADR-010): the deny/ask pair sits ahead
    // of the auto/yolo approve policies, so mode semantics yield to the
    // user decision on private targets — and no mode reaches a metadata
    // endpoint.
    // -----------------------------------------------------------------------

    /// A manager carrying the full default policy chain in `mode`.
    fn test_chain_manager(mode: PermissionMode) -> PermissionManager {
        PermissionManager::new(mode, Vec::new())
    }

    /// A headless manager carrying the full default policy chain in `mode`.
    /// `set_headless` runs before any `Arc` wrapping (it takes `&mut self`).
    fn test_chain_manager_headless(mode: PermissionMode) -> PermissionManager {
        let mut manager = PermissionManager::new(mode, Vec::new());
        manager.set_headless(true);
        manager
    }

    /// The owned inputs a FetchURL policy context borrows from.
    struct FetchCtxBundle {
        args: serde_json::Value,
        approval_rule: String,
        approvals: HashSet<String>,
    }

    impl FetchCtxBundle {
        fn new(url: &str) -> Self {
            Self {
                args: serde_json::json!({ "url": url }),
                approval_rule: crate::tools::net_class::host_of_url(url)
                    .map(|host| crate::tools::net_class::fetch_host_facet(&host))
                    .unwrap_or_else(|| "FetchURL".to_string()),
                approvals: HashSet::new(),
            }
        }

        /// Build a FetchURL policy context over `mode` and the pre-resolved
        /// network classification.
        fn ctx<'a>(
            &'a self,
            bundle: &'a CtxBundle,
            mode: PermissionMode,
            rules: &'a [PermissionRule],
            net_class: Option<(crate::tools::net_class::NetClass, Vec<std::net::IpAddr>)>,
        ) -> PermissionPolicyContext<'a> {
            PermissionPolicyContext {
                tool_name: "FetchURL",
                tool_call_id: "call-fetch",
                args: &self.args,
                approval_rule: &self.approval_rule,
                display: &bundle.display,
                accesses: &[],
                mode,
                rules,
                session_approvals: &self.approvals,
                cancel: &bundle.cancel,
                net_class,
                turn_origin: Default::default(),
                command_text: None,
            }
        }
    }

    fn ip(s: &str) -> std::net::IpAddr {
        s.parse().unwrap()
    }

    /// Given any permission mode (Auto/Yolo), when FetchURL targets an
    /// askable private address, then the chain asks — the ask gate sits
    /// ahead of the mode approve policies, so the user, not the mode,
    /// decides.
    #[test]
    fn should_ask_when_private_fetch_in_auto_mode() {
        let manager = test_chain_manager(PermissionMode::Auto);
        let bundle = CtxBundle::new();
        let fetch = FetchCtxBundle::new("http://10.0.0.1/x");
        let ctx = fetch.ctx(
            &bundle,
            PermissionMode::Auto,
            &[],
            Some((NetClass::Askable, vec![ip("10.0.0.1")])),
        );
        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Ask {
                deny_when_unattended,
                hint,
                ..
            } => {
                assert!(
                    deny_when_unattended,
                    "a private-network ask must reject when unattended"
                );
                // SDR-009 decision 4: the resolution is a fact the URL
                // alone cannot reveal, so the ask carries it as a
                // `resolved_fact` hint — never a policy identifier.
                match hint {
                    Some(ApprovalHint::ResolvedFact { text }) => {
                        assert!(
                            text.as_str().contains("10.0.0.1"),
                            "the resolution hint must name the address it actually reaches: {text}"
                        );
                    }
                    other => {
                        panic!("a private fetch must carry a resolved-fact hint, got {other:?}")
                    }
                }
            }
            other => panic!("an Auto-mode private fetch must Ask, got {other:?}"),
        }
    }

    #[test]
    fn should_ask_when_private_fetch_in_yolo_mode() {
        let manager = test_chain_manager(PermissionMode::Yolo);
        let bundle = CtxBundle::new();
        let fetch = FetchCtxBundle::new("http://10.0.0.1/x");
        let ctx = fetch.ctx(
            &bundle,
            PermissionMode::Yolo,
            &[],
            Some((NetClass::Askable, vec![ip("10.0.0.1")])),
        );
        match manager.evaluate(&ctx) {
            PermissionPolicyResult::Ask {
                deny_when_unattended,
                ..
            } => assert!(
                deny_when_unattended,
                "a private-network ask must reject when unattended"
            ),
            other => panic!("a Yolo-mode private fetch must Ask, got {other:?}"),
        }
    }

    /// Given any permission mode, when FetchURL targets a public address,
    /// then the chain approves — the fetch gates only cover private targets.
    #[test]
    fn should_approve_when_public_fetch_in_any_mode() {
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            let manager = test_chain_manager(mode);
            let bundle = CtxBundle::new();
            let fetch = FetchCtxBundle::new("http://93.184.216.34/");
            let ctx = fetch.ctx(
                &bundle,
                mode,
                &[],
                Some((NetClass::Public, vec![ip("93.184.216.34")])),
            );
            assert!(
                matches!(
                    manager.evaluate(&ctx),
                    PermissionPolicyResult::Approve { .. }
                ),
                "a public fetch must approve in {mode:?}"
            );
        }
    }

    /// Given any permission mode, when FetchURL targets the cloud metadata
    /// endpoint, then the chain denies — no mode approves it.
    #[test]
    fn should_deny_when_metadata_endpoint_in_any_mode() {
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            let manager = test_chain_manager(mode);
            let bundle = CtxBundle::new();
            let fetch = FetchCtxBundle::new("http://169.254.169.254/latest/meta-data/");
            let ctx = fetch.ctx(
                &bundle,
                mode,
                &[],
                Some((NetClass::Metadata, vec![ip("169.254.169.254")])),
            );
            assert!(
                matches!(manager.evaluate(&ctx), PermissionPolicyResult::Deny { .. }),
                "a metadata fetch must deny in {mode:?}"
            );
        }
    }

    /// Given a session approval covering the fetch host facet, when the same
    /// private host is fetched again, then the chain approves (the exemption
    /// self-check passes and DefaultToolApprovePolicy approves FetchURL).
    #[test]
    fn should_approve_when_session_memory_covers_host_in_any_mode() {
        let manager = test_chain_manager(PermissionMode::Manual);
        manager.record_approval("FetchURL(host:10.0.0.1)".to_string());
        let approvals: HashSet<String> = manager.all_session_approvals().into_iter().collect();
        let bundle = CtxBundle::new();
        let fetch = FetchCtxBundle::new("http://10.0.0.1/x");
        let ctx = PermissionPolicyContext {
            tool_name: "FetchURL",
            tool_call_id: "call-fetch",
            args: &fetch.args,
            approval_rule: &fetch.approval_rule,
            display: &bundle.display,
            accesses: &[],
            mode: PermissionMode::Manual,
            rules: &[],
            session_approvals: &approvals,
            cancel: &bundle.cancel,
            net_class: Some((NetClass::Askable, vec![ip("10.0.0.1")])),
            turn_origin: Default::default(),
            command_text: None,
        };
        assert!(matches!(
            manager.evaluate(&ctx),
            PermissionPolicyResult::Approve { .. }
        ));
    }

    /// Given a headless manager, when a private-network fetch ask fires,
    /// then `before_tool_call` translates it to Blocked — no user present
    /// means no private-network fetch (SDR-007 d).
    #[test]
    fn should_reject_when_private_fetch_headless_unattended() {
        let manager = test_chain_manager_headless(PermissionMode::Manual);
        let bundle = CtxBundle::new();
        let fetch = FetchCtxBundle::new("http://10.0.0.1/x");
        let ctx = fetch.ctx(
            &bundle,
            PermissionMode::Manual,
            &[],
            Some((NetClass::Askable, vec![ip("10.0.0.1")])),
        );
        match manager.before_tool_call(&ctx) {
            AuthorizeToolResult::Blocked { reason } => assert!(
                reason.contains("requires user approval"),
                "the headless rejection must name the approval requirement: {reason}"
            ),
            other => panic!("a headless private fetch must be blocked, got {other:?}"),
        }
    }

    /// Given a user deny rule for FetchURL, when a private-network fetch is
    /// requested even in Yolo mode, then the chain denies — user deny rules
    /// sit ahead of the private-network ask gate.
    #[test]
    fn should_deny_when_user_deny_rule_covers_facet() {
        let manager = PermissionManager::new(
            PermissionMode::Yolo,
            vec![user_rule(RuleDecision::Deny, "FetchURL")],
        );
        let rules = manager.effective_rules();
        let bundle = CtxBundle::new();
        let fetch = FetchCtxBundle::new("http://10.0.0.1/x");
        let ctx = PermissionPolicyContext {
            tool_name: "FetchURL",
            tool_call_id: "call-fetch",
            args: &fetch.args,
            approval_rule: &fetch.approval_rule,
            display: &bundle.display,
            accesses: &[],
            mode: PermissionMode::Yolo,
            rules: &rules,
            session_approvals: &HashSet::new(),
            cancel: &bundle.cancel,
            net_class: Some((NetClass::Askable, vec![ip("10.0.0.1")])),
            turn_origin: Default::default(),
            command_text: None,
        };
        assert!(matches!(
            manager.evaluate(&ctx),
            PermissionPolicyResult::Deny { .. }
        ));
    }

    /// Given the PRODUCTION default policy chain (not a synthetic
    /// single-policy chain), when a CreateScheduledTask call is evaluated
    /// in every mode, then the chain answers a never-auto-approve Ask —
    /// no mode policy (Auto/Yolo), no session-approval memory, no
    /// default-approve list consumes it first (review M1: the production
    /// trigger point produces the bit).
    #[test]
    fn should_answer_a_never_auto_approve_ask_for_create_scheduled_task_in_every_mode_via_the_production_chain()
     {
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            let manager = PermissionManager::new(mode, vec![]);
            let bundle = CtxBundle::new();
            let rules = manager.effective_rules();
            let ctx = PermissionPolicyContext {
                tool_name: "CreateScheduledTask",
                tool_call_id: "call-create",
                args: &bundle.args,
                approval_rule: "CreateScheduledTask",
                display: &bundle.display,
                accesses: &[],
                mode,
                rules: &rules,
                session_approvals: &HashSet::new(),
                cancel: &bundle.cancel,
                net_class: None,
                turn_origin: TurnOriginContext::Interactive,
                command_text: None,
            };
            match manager.evaluate(&ctx) {
                PermissionPolicyResult::Ask {
                    never_auto_approve, ..
                } => assert!(
                    never_auto_approve,
                    "the production chain carries the never-auto-approve bit in {mode:?}"
                ),
                other => panic!("the production chain decided {other:?} in {mode:?}"),
            }
        }
    }

    /// Given the headless no-callback window, when the translated ask
    /// carries the never-auto-approve bit (the production
    /// CreateScheduledTask ask's shape), then the outcome is blocked (M1's
    /// translation arm)
    /// — rejected, never auto-approved.
    #[test]
    fn should_block_a_never_auto_approve_ask_in_the_headless_translation() {
        struct ProposalAskPolicy;
        impl PermissionPolicy for ProposalAskPolicy {
            fn name(&self) -> &str {
                "proposal-ask"
            }
            fn evaluate(&self, _ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
                PermissionPolicyResult::Ask {
                    reason: Some("workspace scheduled task creation".to_string()),
                    grant_dir: None,
                    hint: None,
                    deny_when_unattended: false,
                    never_auto_approve: true,
                }
            }
        }
        let mut manager = PermissionManager::new(PermissionMode::Yolo, vec![]);
        manager.policies = vec![Box::new(ProposalAskPolicy)];
        manager.set_headless(true);
        let bundle = CtxBundle::new();
        let rules = manager.effective_rules();
        let ctx = PermissionPolicyContext {
            tool_name: "CreateScheduledTask",
            tool_call_id: "call-create",
            args: &bundle.args,
            approval_rule: "CreateScheduledTask",
            display: &bundle.display,
            accesses: &[],
            mode: PermissionMode::Yolo,
            rules: &rules,
            session_approvals: &HashSet::new(),
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin: TurnOriginContext::Interactive,
            command_text: None,
        };
        match manager.before_tool_call(&ctx) {
            AuthorizeToolResult::Blocked { reason } => assert!(
                reason.contains("真实用户决策"),
                "the headless translation names the human-decision requirement: {reason}"
            ),
            other => panic!("the headless translation approved: {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// C2 / stage-2 batch 4b — the never-auto-approve posture's 12-cell matrix
// (§9.3 B1: three permission modes × two headless states × three turn
// origins; a creation approval's outcome is one of 呈面等待 / 断连等待 /
// 拒绝 — never Approved).
// ---------------------------------------------------------------------------
#[cfg(test)]
mod never_auto_approve_matrix_tests {
    use super::*;

    /// The creation-approval ask (the shape the CreateScheduledTask channel
    /// emits): a plain ask carrying the never-auto-approve bit.
    fn creation_ask(never: bool) -> PermissionPolicyResult {
        PermissionPolicyResult::Ask {
            reason: Some("workspace scheduled task creation".to_string()),
            grant_dir: None,
            hint: None,
            deny_when_unattended: false,
            never_auto_approve: never,
        }
    }

    /// One cell of the matrix: a manager in the given mode (with the given
    /// headless posture), evaluating the proposal ask under the given turn
    /// origin. Returns the BEFORE-translation policy outcome plus the
    /// translated authorize result.
    fn cell(
        mode: PermissionMode,
        headless: bool,
        turn_origin: TurnOriginContext,
    ) -> (PermissionPolicyResult, AuthorizeToolResult) {
        // A manager whose chain is exactly one policy returning the ask —
        // the matrix judges the TRANSLATION layer (mode × presence), which
        // must not consult any other policy.
        struct CreationAskPolicy;
        impl PermissionPolicy for CreationAskPolicy {
            fn name(&self) -> &str {
                "creation-ask"
            }
            fn evaluate(&self, _ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
                creation_ask(true)
            }
        }
        let mut manager = PermissionManager::new(mode, vec![]);
        manager.policies = vec![Box::new(CreationAskPolicy)];
        if headless {
            manager.set_headless(true);
        }
        let bundle = super::tests::CtxBundle::new();
        let approvals = HashSet::new();
        let rules = manager.effective_rules();
        let ctx = PermissionPolicyContext {
            tool_name: "CreateScheduledTask",
            tool_call_id: "call-1",
            args: &bundle.args,
            approval_rule: "CreateScheduledTask",
            display: &bundle.display,
            accesses: &[],
            mode,
            rules: &rules,
            session_approvals: &approvals,
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin,
            command_text: None,
        };
        let policy = manager.evaluate(&ctx);
        let translated = manager.before_tool_call(&ctx);
        (policy, translated)
    }

    /// [`Self::cell`] takes the origin the caller builds, so this matrix
    /// fixes ONE origin shape for every cell — the pre-batch-2
    /// `reject_asks: true, workspace: false` record (the field's original
    /// values; the matrix predates the A4 three-mode split).
    ///
    /// **Ownership has moved**: the real A4 property — which of the three
    /// task modes parks / allows / rejects an ask under a WORKSPACE run's
    /// origin (`workspace: true`, `reject_asks` derived from
    /// `PermissionMode::posture()`) — is pinned by the hooks-layer matrix
    /// `turn_flow::hooks::should_route_an_ask_by_the_task_mode_when_the_run_is_unattended`
    /// (its `a4_cell` fixture drives a real `TurnFlowHooks` with a wired
    /// gate). Do NOT mirror the A4
    /// attributes here: a second copy would only drift out of sync with the
    /// hooks-layer authority. This matrix keeps its narrower claim — the
    /// TRANSLATION layer never auto-approves a never-auto-approve ask.
    ///
    /// The three translate outcomes it allows: presented-waiting
    /// (blocked-with-approval-required = the ask reached the presented
    /// channel), disconnect-wait (headless + never → blocked with the
    /// never-auto-approve receipt), or rejection (unattended deny). The
    /// assertion is that NO cell lands on `Approved`.
    #[test]
    fn should_never_translate_a_never_auto_approve_ask_to_approved_in_any_matrix_cell() {
        for mode in [
            PermissionMode::Manual,
            PermissionMode::Auto,
            PermissionMode::Yolo,
        ] {
            for headless in [false, true] {
                for origin in [
                    TurnOriginContext::Interactive,
                    TurnOriginContext::Cron {
                        reject_asks: true,
                        workspace: false,
                        readonly: false,
                        task_id: "t".to_string(),
                    },
                    TurnOriginContext::Cron {
                        reject_asks: true,
                        workspace: true,
                        readonly: false,
                        task_id: "t".to_string(),
                    },
                ] {
                    let (policy, translated) = cell(mode, headless, origin.clone());
                    // The policy chain's verdict stays an Ask (the mode
                    // policies never got to approve it — the chain is the
                    // single proposal-ask policy).
                    assert!(
                        matches!(policy, PermissionPolicyResult::Ask { .. }),
                        "policy outcome changed: {mode:?} {origin:?}"
                    );
                    // The translated outcome is never Approved — the
                    // never-auto-approve bit holds in every cell.
                    assert!(
                        !matches!(translated, AuthorizeToolResult::Approved { .. }),
                        "cell approved a never-auto-approve ask: mode={mode:?} \
                         headless={headless} origin={origin:?}"
                    );
                }
            }
        }
    }

    /// The B1 special (V16c): a headless translation (the "yolo/auto + the
    /// user present but the client disconnected" window) must reject a
    /// never-auto-approve ask — the exact branch that auto-approves
    /// ordinary asks must not consume the proposal approval.
    #[test]
    fn should_reject_a_never_auto_approve_ask_when_headless_even_in_auto_or_yolo_mode() {
        for mode in [PermissionMode::Auto, PermissionMode::Yolo] {
            let (_, translated) = cell(mode, true, TurnOriginContext::Interactive);
            match translated {
                AuthorizeToolResult::Blocked { reason } => assert!(
                    reason.contains("真实用户决策"),
                    "the never-auto-approve receipt names the human-decision \
                     requirement: {reason}"
                ),
                other => panic!("headless {mode:?} cell translated to {other:?}"),
            }
        }
    }

    /// An ordinary headless ask (no never-auto-approve bit) in auto mode
    /// still auto-approves — the bit's presence, not the branch, is what
    /// changed (the control cell keeps the pre-4b behavior).
    #[test]
    fn should_still_auto_approve_an_ordinary_ask_in_headless_mode() {
        struct OrdinaryAskPolicy;
        impl PermissionPolicy for OrdinaryAskPolicy {
            fn name(&self) -> &str {
                "ordinary-ask"
            }
            fn evaluate(&self, _ctx: &PermissionPolicyContext) -> PermissionPolicyResult {
                creation_ask(false)
            }
        }
        let mut manager = PermissionManager::new(PermissionMode::Auto, vec![]);
        manager.policies = vec![Box::new(OrdinaryAskPolicy)];
        manager.set_headless(true);
        let bundle = super::tests::CtxBundle::new();
        let approvals = HashSet::new();
        let rules = manager.effective_rules();
        let ctx = PermissionPolicyContext {
            tool_name: "Bash",
            tool_call_id: "call-1",
            args: &bundle.args,
            approval_rule: "Bash",
            display: &bundle.display,
            accesses: &[],
            mode: PermissionMode::Auto,
            rules: &rules,
            session_approvals: &approvals,
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin: TurnOriginContext::Interactive,
            command_text: None,
        };
        assert!(matches!(
            manager.before_tool_call(&ctx),
            AuthorizeToolResult::Approved { .. }
        ));
    }

    /// An unattended cron turn rejects the proposal ask too (the "无人"
    /// column): structurally nobody can approve — the never-auto-approve
    /// bit rides the same rejection the ask-deny posture applies.
    #[test]
    fn should_reject_a_never_auto_approve_ask_on_an_unattended_cron_turn() {
        let (_, translated) = cell(
            PermissionMode::Yolo,
            false,
            TurnOriginContext::Cron {
                reject_asks: true,
                workspace: true,
                readonly: false,
                task_id: "t".to_string(),
            },
        );
        match translated {
            AuthorizeToolResult::Blocked { reason } => assert!(
                reason.contains("问询即拒"),
                "the legacy ask-deny rejection lands: {reason}"
            ),
            other => panic!("unattended cell translated to {other:?}"),
        }
    }

    // ------------------------------------------------------------------
    // RequestDirectoryGrantAskPolicy (M1 command fence upgrade loop)
    // ------------------------------------------------------------------

    /// Evaluate one RequestDirectoryGrant call over the PRODUCTION chain
    /// with `args`. The manager owns the rules/approvals the context
    /// borrows — the bundle outlives the single evaluation.
    fn evaluate_grant_application(
        manager: &PermissionManager,
        mode: PermissionMode,
        args: &serde_json::Value,
    ) -> PermissionPolicyResult {
        let bundle = crate::permission::tests::CtxBundle::new();
        let rules = manager.effective_rules();
        let approvals: HashSet<String> = manager.all_session_approvals().into_iter().collect();
        let ctx = PermissionPolicyContext {
            tool_name: "RequestDirectoryGrant",
            tool_call_id: "call-grant",
            args,
            approval_rule: "RequestDirectoryGrant",
            display: &bundle.display,
            accesses: &[],
            mode,
            rules: &rules,
            session_approvals: &approvals,
            cancel: &bundle.cancel,
            net_class: None,
            turn_origin: TurnOriginContext::Interactive,
            command_text: None,
        };
        manager.evaluate(&ctx)
    }

    /// Given a manual-mode session and an application for an existing
    /// outside directory, when the production chain evaluates it, then the
    /// answer is the grant ask — grant_dir is that directory's canonical
    /// form, never auto-approvable, the justification riding the reason.
    #[test]
    fn should_ask_with_the_grant_dir_when_a_manual_application_names_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PermissionManager::new(PermissionMode::Manual, vec![]);
        match evaluate_grant_application(
            &manager,
            PermissionMode::Manual,
            &serde_json::json!({
                "path": dir.path().display().to_string(),
                "justification": "the build cache lives here"
            }),
        ) {
            PermissionPolicyResult::Ask {
                reason,
                grant_dir,
                never_auto_approve,
                deny_when_unattended,
                ..
            } => {
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(dir.path().canonicalize().unwrap().as_path()),
                    "the ask must carry the applied directory as the grant target"
                );
                assert!(!never_auto_approve, "the grant loop is session/persist");
                assert!(!deny_when_unattended);
                assert_eq!(reason.as_deref(), Some("the build cache lives here"));
            }
            other => panic!("expected the grant ask, got {other:?}"),
        }
    }

    /// Given a yolo-mode session (no auto-approve arm may swallow the
    /// application), when it is evaluated, then the grant ask still lands —
    /// the user decides on a fence widening in every fenced mode.
    #[test]
    fn should_ask_with_the_grant_dir_in_yolo_mode_too() {
        let dir = tempfile::tempdir().unwrap();
        let manager = PermissionManager::new(PermissionMode::Yolo, vec![]);
        match evaluate_grant_application(
            &manager,
            PermissionMode::Yolo,
            &serde_json::json!({
                "path": dir.path().display().to_string(),
                "justification": "needed for the build"
            }),
        ) {
            PermissionPolicyResult::Ask { grant_dir, .. } => assert_eq!(
                grant_dir.as_deref(),
                Some(dir.path().canonicalize().unwrap().as_path()),
                "yolo must not auto-approve the application away"
            ),
            other => panic!("expected the grant ask in yolo, got {other:?}"),
        }
    }

    /// Given auto mode, when an application is evaluated, then the chain
    /// denies with the closed-channel message — no approval card exists in
    /// auto mode (the deviation recorded in ADR-002: registered, denied).
    #[test]
    fn should_deny_with_the_closed_channel_message_when_auto_mode() {
        let manager = PermissionManager::new(PermissionMode::Auto, vec![]);
        match evaluate_grant_application(
            &manager,
            PermissionMode::Auto,
            &serde_json::json!({
                "path": "/tmp/elsewhere",
                "justification": "fixture"
            }),
        ) {
            PermissionPolicyResult::Deny { message, .. } => assert_eq!(
                message.as_deref(),
                Some(crate::tools::request_directory_grant::AUTO_MODE_CHANNEL_CLOSED_MESSAGE),
                "auto mode must answer the closed-channel text"
            ),
            other => panic!("auto mode must deny the channel, got {other:?}"),
        }
    }

    /// Given a session approval remembering the bare tool name (the
    /// pre-M1 window, or a hand-written always-allow rule), when an
    /// application for a NEW directory is evaluated, then the chain still
    /// asks — a remembered rule can never hand out a different directory.
    #[test]
    fn should_still_ask_when_the_session_already_approved_the_tool_name() {
        let manager = PermissionManager::new(PermissionMode::Manual, vec![]);
        manager.record_approval("RequestDirectoryGrant".to_string());
        match evaluate_grant_application(
            &manager,
            PermissionMode::Manual,
            &serde_json::json!({
                "path": "/tmp/elsewhere",
                "justification": "a second directory"
            }),
        ) {
            PermissionPolicyResult::Ask { grant_dir, .. } => {
                assert_eq!(
                    grant_dir.as_deref(),
                    Some(std::path::Path::new("/tmp/elsewhere"))
                );
            }
            other => panic!("a remembered tool-name approval must not grant, got {other:?}"),
        }
    }

    /// Given a malformed application (relative path), when it is
    /// evaluated, then the policy has no opinion and the chain falls
    /// through to the ordinary ask — the tool's own validation refuses it
    /// with the actionable message, never a grant card.
    #[test]
    fn should_not_raise_a_grant_ask_for_a_relative_path() {
        let manager = PermissionManager::new(PermissionMode::Manual, vec![]);
        match evaluate_grant_application(
            &manager,
            PermissionMode::Manual,
            &serde_json::json!({ "path": "build/cache", "justification": "x" }),
        ) {
            PermissionPolicyResult::Ask { grant_dir, .. } => assert!(
                grant_dir.is_none(),
                "a relative path must not become a grant target"
            ),
            other => panic!("expected the fallback ask, got {other:?}"),
        }
    }

    /// Given any other tool, when the production chain evaluates it, then
    /// the new policy has no opinion — the existing chains keep deciding.
    #[test]
    fn should_pass_for_every_other_tool() {
        let policy = policies::RequestDirectoryGrantAskPolicy;
        let manager = PermissionManager::new(PermissionMode::Manual, vec![]);
        let bundle = super::tests::CtxBundle::new();
        let rules = manager.effective_rules();
        for tool in ["Bash", "Read", "CreateScheduledTask", "Write"] {
            let ctx = PermissionPolicyContext {
                tool_name: tool,
                tool_call_id: "call-passthrough",
                args: &bundle.args,
                approval_rule: tool,
                display: &bundle.display,
                accesses: &[],
                mode: PermissionMode::Manual,
                rules: &rules,
                session_approvals: &HashSet::new(),
                cancel: &bundle.cancel,
                net_class: None,
                turn_origin: TurnOriginContext::Interactive,
                command_text: None,
            };
            assert!(
                matches!(policy.evaluate(&ctx), PermissionPolicyResult::Pass),
                "{tool} must not be touched by the grant policy"
            );
        }
    }
}
