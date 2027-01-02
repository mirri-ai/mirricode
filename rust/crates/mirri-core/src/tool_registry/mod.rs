//! Tool registry — manages builtin, user, and MCP tool registrations.
//!
//! The [`ToolManager`] holds three independent maps:
//! - `builtin_tools` — constructed conditionally (core tools like Read, Write, Bash)
//! - `user_tools` — RPC-backed tools registered by the host
//! - `mcp_tools` — server-qualified tools from MCP servers
//!
//! The tool table is precomputed eagerly on every mutation and cached in
//! `ToolManager::cached_table`. [`ToolManager::loop_tools`] returns a clone
//! of this cache, avoiding per-step sort + dedup + filter-map. Every
//! mutating method MUST call `ToolManager::recompute_table` to keep the
//! cache consistent.

pub mod arg_converter;
pub mod args_validator;
pub mod cancellation;
pub mod execution;
pub(crate) mod mcp_naming;
pub mod scheduler;

/// Config and transcript legacy name for the string-replace file tool.
pub const STR_REPLACE_TOOL_NAME: &str = "StrReplace";
const STR_REPLACE_LEGACY_ALIASES: &[&str] = &["Edit"];

/// Map a tool name from a tool call, profile whitelist, or permission rule
/// to the builtin registry key when the public name was renamed.
fn resolve_builtin_lookup_name(name: &str) -> &str {
    if STR_REPLACE_LEGACY_ALIASES.contains(&name) {
        STR_REPLACE_TOOL_NAME
    } else {
        name
    }
}

fn whitelist_tool_names_equivalent(entry: &str, tool_name: &str) -> bool {
    entry == tool_name
        || matches!(
            (entry, tool_name),
            ("Edit", "StrReplace") | ("StrReplace", "Edit")
        )
}

// Re-export key types and functions for convenience.
pub use args_validator::{ToolArgsValidator, ValidatorCache};
pub use cancellation::{
    CANCELLED_BY_USER_STOP_NOTE, CancellationClass, cancellation_class_for,
    cancellation_class_for_origin, midflight_confession, not_started_confession,
};
pub use execution::{
    BlockedToolCall, DispatchedToolCall, PreflightResult, PrepareResult, PreparedToolCall,
    RejectedToolCall, SyntheticToolCall, ValidatedToolCall, execute_tool_batch,
    preflight_tool_call, prepare_tool_call, run_tool_batch,
};
// The scheduler's cancellation guards settle through the confession factory
// (`cancellation`), so every surface that settles a cancelled tool call — the
// scheduler's race, its not-started guards, `ContextMemory`'s forced
// settlement, and a cooperating tool that settles itself (the MCP bridge) —
// reads ONE narrative per kill mode.
pub use scheduler::{PendingToolTask, schedule_and_execute};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use crate::tool::{Tool, ToolDefinition};

/// The disclosure entry point's tool name.
///
/// `recompute_table` pins it at the stable core's tail whenever disclosure is
/// on (see that method's doc for why), so the literal lives here rather than
/// being spelled out at the pin site. It is `pub(crate)` because the engine's
/// first-turn tool-choice gate reads the same anchor off the table a request
/// carries (ADR-10-R3): the entry point's presence IS "something is still
/// retrievable".
pub(crate) const SELECT_TOOLS_NAME: &str = "select_tools";

/// Built-in façade tool names (SDR-015 / ADR-10-R5).
pub const GET_DYNAMIC_TOOLS_NAME: &str = "GetDynamicTools";
pub const CALL_DYNAMIC_TOOL_NAME: &str = "CallDynamicTool";

/// An MCP tool entry (server-qualified).
///
/// MCP tools are registered with the server name they belong to, and carry a
/// `loaded` flag for progressive disclosure: only loaded MCP tools appear in
/// the tool table when disclosure is active.
#[derive(Clone)]
pub struct McpToolEntry {
    /// The MCP server that provides this tool.
    pub server: String,
    /// The tool implementation.
    pub tool: Arc<dyn Tool>,
    /// Whether this tool has been loaded into context via `select_tools`.
    pub loaded: bool,
}

/// One row of the user-tool management read face (`tool.listUserTools`):
/// the registration payload plus the tool's current visibility to the LLM.
#[derive(Clone, Debug)]
pub struct UserToolInfo {
    /// The registered name.
    pub name: String,
    /// The registered description.
    pub description: String,
    /// The registered JSON-schema parameters (the payload the host
    /// supplied at registration time).
    pub parameters: serde_json::Value,
    /// Whether the name is in the active set (the tool is LLM-visible).
    pub enabled: bool,
}

impl std::fmt::Debug for McpToolEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpToolEntry")
            .field("server", &self.server)
            .field("tool_name", &self.tool.name())
            .field("loaded", &self.loaded)
            .finish()
    }
}

/// The disclosure verdict for one tool name, as the tool table sees it.
///
/// This is the question `select_tools` asks of the registry, answered from the
/// same state `loop_tools` serves — the table is the model's actual view, so
/// "loadable" and "already in the table" are decided against it rather than
/// against a second set of names kept in step by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadableState {
    /// An MCP entry that is still withheld and admitted to the table: after a
    /// load its definition ships whole in the next request.
    Unloaded,
    /// Already a table member — a loaded MCP tool, or a builtin/user tool.
    InTable,
    /// Neither a loadable MCP tool nor a visible one: absent from every
    /// registry, whitelisted away, or shadowed by a builtin/user tool of the
    /// same name.
    Absent,
}

/// Why a registered tool the model called is not in the table — the
/// distinction the off-table intercept words its advice from (US6.3).
///
/// The three answers are disjoint by construction (see
/// [`ToolManager::off_table_reason`]): a tool is either still on offer to
/// `select_tools`, held back by the activation policy, or somewhere the
/// engine cannot serve from — and each needs different advice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffTableReason {
    /// On offer to `select_tools` but not loaded yet ([`LoadableState::Unloaded`]).
    NotLoaded,
    /// Denied by the activation policy (the explicit active set, the
    /// mode-gate, or the host's `disallowed_tools`): no load can admit it.
    PolicyDenied,
    /// Registered but served by no face this turn — its server is not on
    /// this turn's tool list, or a builtin/user tool shadows it.
    Unavailable,
}

/// Which registry owns a tool's execution.
///
/// Mirrors [`ToolManager::find_tool`]'s lookup order, so the answer names the
/// implementation that actually runs — the input the cancellation confession
/// factory classifies from ([`cancellation_class_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionOrigin {
    /// A builtin tool constructed by the engine.
    Builtin,
    /// An RPC-backed tool registered by the host.
    User,
    /// A server-qualified tool from an MCP server.
    Mcp,
}

/// The tool registry. Manages builtin, user, and MCP tools.
///
/// Tool lookup order is builtin → user → MCP (see [`ToolManager::find_tool`]).
/// The registry is re-read before every step via [`ToolManager::loop_tools`]
/// to produce the tool definition list for the LLM call.
///
/// `Clone` is the turn-entry snapshot: a turn does not hold the registry's
/// read guard for its duration (that guard was the deadlock half — see the
/// registration paths' `try_write` retry); it clones the table once and
/// runs on the frozen view, which is semantically what the guard already
/// provided (writers could not run under a turn-held read guard anyway).
#[derive(Clone)]
pub struct ToolManager {
    builtin_tools: HashMap<String, Arc<dyn Tool>>,
    user_tools: HashMap<String, Arc<dyn Tool>>,
    mcp_tools: HashMap<String, McpToolEntry>,
    /// The set of enabled tool names (from profile/config).
    enabled_tools: Vec<String>,
    /// Whether `enabled_tools` is an explicit whitelist (set via
    /// [`ToolManager::set_active_tools`], i.e. the
    /// `AgentScopeConfig.enabled_tools = Some(_)` arm) rather than the
    /// "all registered builtin/user tools" default filled in by
    /// [`ToolManager::enable_all_registered`]. When `true`,
    /// [`recompute_table`](Self::recompute_table) filters MCP tool names
    /// through the whitelist too, so a server that connects after the
    /// agent was created cannot leak tools past the whitelist (the btw
    /// fork's all-tools veto, F-P11a-2).
    enabled_tools_explicit: bool,
    /// Mode-gated builtin tools hidden from the LLM table (e.g. the
    /// collaboration tools, exposed only after the host enters
    /// collaboration mode). The tools stay registered in `builtin_tools`
    /// and resolvable via [`find_tool`](Self::find_tool) — this set only
    /// keeps them out of [`loop_tools`](Self::loop_tools), and it is
    /// authoritative even under an explicit whitelist (see
    /// [`recompute_table`](Self::recompute_table)).
    builtin_disabled: HashSet<String>,
    /// Whether progressive disclosure is active.
    disclosure_enabled: bool,
    /// MCP tools are exposed only via [`GET_DYNAMIC_TOOLS_NAME`] /
    /// [`CALL_DYNAMIC_TOOL_NAME`] (no qualified `mcp__…` rows in the table).
    mcp_unified_facade: bool,
    /// The MCP servers whose tools bypass the deferred directory
    /// (`[progressive-disclosure] resident_servers`): a resident tool is a
    /// table member from registration, as if loaded. Read only by
    /// [`recompute_table`](Self::recompute_table) and
    /// [`deferred_catalog_by_server`](Self::deferred_catalog_by_server) — the
    /// registry mutation paths never consult it, which is what keeps
    /// residency from becoming a second, drifting notion of "loaded".
    resident_servers: Vec<String>,
    /// The set of loaded MCP tool names (via `select_tools`).
    loaded_mcp_tools: Vec<String>,
    /// How many compaction-boundary resets this registry has seen. A turn
    /// view is a snapshot taken at generation N; if this counter has moved
    /// by the time the turn ends, a compaction landed meanwhile and the turn
    /// ran on a baseline the summary invalidated — the turn's loads must not
    /// be replayed onto the live registry (see
    /// [`TurnFlow`](crate::turn_flow::TurnFlow)'s load write-back).
    disclosure_epoch: u64,
    /// The tool table this manager serves instead of its own, when it was
    /// frozen for one turn ([`ToolManager::with_frozen_table`]). It answers
    /// two questions with different lifetimes: which names the turn's request
    /// carried ([`loop_tools`](Self::loop_tools), verbatim), and which of the
    /// withheld ones the turn may start serving later.
    frozen_table: Option<FrozenTable>,
    /// Precomputed tool table (rebuilt on every mutation).
    /// Avoids sort + dedup + filter_map on every `loop_tools()` call,
    /// which the design (§2.3, §4.4) identifies as a per-step hot path.
    cached_table: Vec<ToolDefinition>,
}

/// The turn's frozen tool view (see [`ToolManager::with_frozen_table`]).
#[derive(Clone)]
struct FrozenTable {
    /// The tool list the turn's request carried, served verbatim by
    /// [`ToolManager::loop_tools`].
    names: Arc<Vec<ToolDefinition>>,
    /// The deferred members of that list at freeze time — the only names the
    /// view may start serving later, and only once loaded.
    deferred_in_table: Vec<String>,
}

impl ToolManager {
    /// Create an empty tool manager.
    pub fn new() -> Self {
        Self {
            builtin_tools: HashMap::new(),
            user_tools: HashMap::new(),
            mcp_tools: HashMap::new(),
            enabled_tools: Vec::new(),
            enabled_tools_explicit: false,
            builtin_disabled: HashSet::new(),
            disclosure_enabled: false,
            mcp_unified_facade: false,
            resident_servers: Vec::new(),
            loaded_mcp_tools: Vec::new(),
            disclosure_epoch: 0,
            frozen_table: None,
            cached_table: Vec::new(),
        }
    }

    /// A view of `self` whose table is `table` — the snapshot the turn was
    /// handed, for the tool resolution that runs against it.
    ///
    /// The model is answered from the table it was given: a tool registered
    /// after this turn's request went out is not something the model could
    /// have called. Resolution therefore needs two facts at once — the live
    /// registry (which names exist at all, and why one is withheld) and the
    /// turn's table (which of them the model could actually reach). This
    /// constructor joins them without closing either gap: [`find_tool`] and
    /// [`execution_origin`] consult the live registry AND require table
    /// membership, while the disclosure verdicts ([`loadable_state`],
    /// [`off_table_reason`]) keep reading the live state, since they answer
    /// what a *load* would do rather than what the model was shown.
    ///
    /// [`find_tool`]: Self::find_tool
    /// [`execution_origin`]: Self::execution_origin
    /// [`loadable_state`]: Self::loadable_state
    /// [`off_table_reason`]: Self::off_table_reason
    pub fn with_frozen_table(mut self, table: Vec<ToolDefinition>) -> Self {
        // Which of the table's members were DEFERRED at freeze time: only
        // those may start resolving later, once the turn loads them.
        let deferred_in_table: Vec<String> = table
            .iter()
            .map(|definition| definition.name.clone())
            .filter(|name| self.mcp_tools.get(name).is_some_and(|entry| !entry.loaded))
            .collect();
        self.frozen_table = Some(FrozenTable {
            names: Arc::new(table),
            deferred_in_table,
        });
        self
    }

    /// Whether the MCP entry for `name` is in the loaded state — the fact the
    /// rejection wording needs to tell "a load a policy now holds back" from
    /// "a name the policy never admitted".
    pub fn mcp_tool_is_loaded(&self, name: &str) -> bool {
        self.mcp_tools.get(name).is_some_and(|entry| entry.loaded)
    }

    /// Whether `name` was in the request's tool list for this view — always
    /// `true` for a live registry, which has no request of its own.
    pub fn is_tool_served(&self, name: &str) -> bool {
        self.is_served(name)
    }

    /// Whether `name` resolves on this view — always `true` live.
    ///
    /// On a frozen view a name is served when it is a table member, or when it
    /// was a DEFERRED table member at freeze time and has since been loaded:
    /// the turn's table grows by exactly the loads its own `select_tools`
    /// performed, and by nothing else. Freezing the raw table would refuse
    /// every fresh load, and the model would see "Loaded" and then be told to
    /// load the same tool again.
    fn is_served(&self, name: &str) -> bool {
        let Some(frozen) = self.frozen_table.as_ref() else {
            return true;
        };
        frozen
            .names
            .iter()
            .any(|definition| definition.name == name)
            || (frozen.deferred_in_table.iter().any(|n| n == name) && self.mcp_tool_is_loaded(name))
    }

    /// Recompute the cached tool table from current state.
    ///
    /// The table is assembled as two disjoint segments, concatenated in this
    /// order — there is no global re-sort across the boundary:
    ///
    /// 1. the **stable core** — every enabled tool that does not resolve to
    ///    an MCP entry (builtin + user), sorted lexicographically so its
    ///    order never depends on a HashMap's iteration order;
    /// 2. the **append segment** — the MCP tools, ordered by the sequence
    ///    `select_tools` loaded them in.
    ///
    /// What orders the append segment depends on the disclosure switch:
    ///
    /// - **disclosure on:** the load order, so a load only extends the tail.
    ///   A core member therefore keeps its position for the life of the
    ///   session, and the provider's cached prompt prefix stays valid
    ///   (SDR-011's "the table only grows, never re-sorts" invariant).
    /// - **disclosure off:** lexicographic, because every MCP tool is a
    ///   static-table member and there is no load order to honour; the
    ///   segment still follows the core rather than merging with it.
    ///
    /// So the two switches produce, respectively:
    ///
    /// ```text
    /// disclosure on : sorted(core) ++ load_order(loaded MCP + resident MCP)
    /// disclosure off: sorted(core) ++ sorted(all MCP)
    /// ```
    ///
    /// Under disclosure, a **resident** server's tools (the
    /// `[progressive-disclosure] resident_servers` tier) are admitted as if
    /// loaded: they are table members from registration, appended after the
    /// genuinely loaded ones in name order (residency is a config tier, not a
    /// user action, so it has no load history to replay — name order is the
    /// deterministic stand-in, the same reason the disclosure-off segment is
    /// sorted). Residency relaxes the disclosure gate only: the explicit
    /// whitelist still filters the segment, so a resident tool the profile
    /// never admitted stays out ("filter first, disclose after").
    ///
    /// Note that both are **segment-wise** sorts — a table with a builtin
    /// `Write` and an MCP `Read` reads `[Write, Read]`, not `[Read, Write]`
    /// as a global sort would produce (see
    /// `should_order_the_mcp_segment_after_the_stable_core_when_disclosure_is_off`).
    ///
    /// Called eagerly at the end of every mutating setter so that
    /// [`loop_tools`](Self::loop_tools) is a cheap clone instead of a
    /// full sort + dedup + filter_map on every step.
    fn recompute_table(&mut self) {
        self.cached_table = self.definitions_for_row_names(&self.table_row_names(false));
    }

    /// Row-order tool list for a projection tier: `native_tier = false` is the
    /// cached fallback view ([`loop_tools`](Self::loop_tools)); `true` is the
    /// native defer_loading view (disclosure on only — every eligible MCP row).
    fn table_row_names(&self, native_tier: bool) -> Vec<String> {
        let core = self.stable_core_row_names();
        let mut appended = self.mcp_append_row_names(native_tier);
        if self.enabled_tools_explicit {
            appended.retain(|name| {
                self.enabled_tools
                    .iter()
                    .any(|enabled| whitelist_entry_matches(enabled, name))
            });
        }
        let mut names = core;
        names.append(&mut appended);
        let mut seen = HashSet::new();
        names.retain(|name| seen.insert(name.clone()));
        names
    }

    fn stable_core_row_names(&self) -> Vec<String> {
        let mut core: Vec<String> = self
            .enabled_tools
            .iter()
            .filter(|name| !self.builtin_disabled.contains(*name))
            .filter(|name| {
                if self.disclosure_enabled {
                    return true;
                }
                !matches!(
                    name.as_str(),
                    SELECT_TOOLS_NAME | GET_DYNAMIC_TOOLS_NAME | CALL_DYNAMIC_TOOL_NAME
                )
            })
            .filter(|name| !self.resolves_to_mcp(name))
            .cloned()
            .collect();
        core.sort();
        if self.mcp_facade_tools_active() {
            core.retain(|name| {
                name != SELECT_TOOLS_NAME
                    && name != GET_DYNAMIC_TOOLS_NAME
                    && name != CALL_DYNAMIC_TOOL_NAME
            });
            core.push(GET_DYNAMIC_TOOLS_NAME.to_string());
            core.push(CALL_DYNAMIC_TOOL_NAME.to_string());
        } else if self.disclosure_enabled {
            core.retain(|name| {
                name != SELECT_TOOLS_NAME
                    && name != GET_DYNAMIC_TOOLS_NAME
                    && name != CALL_DYNAMIC_TOOL_NAME
            });
            if self.is_a_tool_loadable() {
                core.push(SELECT_TOOLS_NAME.to_string());
            }
        }
        core
    }

    fn mcp_facade_tools_active(&self) -> bool {
        self.disclosure_enabled && self.mcp_unified_facade && !self.mcp_tools.is_empty()
    }

    /// Whether the session uses the MCP unified façade (disclosure + flag + MCP registered).
    pub fn mcp_unified_facade_active(&self) -> bool {
        self.mcp_facade_tools_active()
    }

    fn loaded_mcp_names_in_journal_order(&self) -> Vec<String> {
        self.loaded_mcp_tools
            .iter()
            .filter(|name| self.mcp_tools.get(*name).is_some_and(|entry| entry.loaded))
            .cloned()
            .collect()
    }

    fn resident_mcp_names_sorted(&self, skip: &[String]) -> Vec<String> {
        let mut resident: Vec<String> = self
            .mcp_tools
            .iter()
            .filter(|(name, entry)| self.is_resident_server(&entry.server) && !skip.contains(name))
            .map(|(name, _)| name.clone())
            .collect();
        resident.sort();
        resident
    }

    fn mcp_append_row_names(&self, native_tier: bool) -> Vec<String> {
        if self.mcp_facade_tools_active() {
            return Vec::new();
        }
        if !self.disclosure_enabled {
            let mut all: Vec<String> = self.mcp_tools.keys().cloned().collect();
            all.sort();
            return all;
        }
        let loaded = self.loaded_mcp_names_in_journal_order();
        if !native_tier {
            let mut appended = loaded;
            appended.append(&mut self.resident_mcp_names_sorted(&appended));
            return appended;
        }
        let mut appended = loaded;
        appended.append(&mut self.resident_mcp_names_sorted(&appended));
        let mut still_unlisted: Vec<String> = self
            .mcp_tools
            .keys()
            .filter(|name| !appended.contains(name))
            .cloned()
            .collect();
        still_unlisted.sort();
        appended.append(&mut still_unlisted);
        appended
    }

    fn definitions_for_row_names(&self, names: &[String]) -> Vec<ToolDefinition> {
        names
            .iter()
            .filter_map(|name| {
                self.find_tool(name).map(|tool| {
                    let mut def = ToolDefinition::from(tool.as_ref());
                    // A deferred entry is one still withheld from the model on the
                    // fallback tier. On the native tier (`table_row_names(true)` with
                    // disclosure on) unloaded, non-resident MCP rows are present and
                    // this predicate marks them. On the fallback tier the append
                    // segment admits only loaded + resident MCP names, so the
                    // predicate never fires there — see the mutual-exclusion note in
                    // `should_not_mark_the_shadowing_builtin_deferred_when_the_mcp_entry_is_unloaded`.
                    if self.disclosure_enabled
                        && self.resolves_to_mcp(name)
                        && self.mcp_tools.get(name).is_some_and(|entry| {
                            !entry.loaded && !self.is_resident_server(&entry.server)
                        })
                    {
                        def.deferred = true;
                    }
                    def
                })
            })
            .collect()
    }

    /// Whether `name` resolves to an MCP entry in [`find_tool`](Self::find_tool)
    /// order.
    ///
    /// A builtin or user tool of the same name shadows the MCP entry, so such
    /// a name belongs to the stable core even though `mcp_tools` also holds
    /// it.
    fn resolves_to_mcp(&self, name: &str) -> bool {
        !self.builtin_tools.contains_key(name)
            && !self.user_tools.contains_key(name)
            && self.mcp_tools.contains_key(name)
    }

    /// Whether `server` is on the resident tier (`[progressive-disclosure]
    /// resident_servers`): its tools are table members whether loaded or not.
    fn is_resident_server(&self, server: &str) -> bool {
        self.resident_servers
            .iter()
            .any(|resident| resident == server)
    }

    /// Whether any MCP tool is actually on offer to `select_tools` — deferred
    /// (in the catalog, not loaded) and admitted by an explicit whitelist when
    /// one is set.
    ///
    /// This is the pin's precondition in
    /// [`recompute_table`](Self::recompute_table). A resident server's tools
    /// are table members already, so they are not loadable; and a tool the
    /// whitelist never admitted is one `load_mcp_tool`'s verdict
    /// ([`loadable_state`](Self::loadable_state)) reports `Absent`, so pinning
    /// the entry point for it would advertise a directory it cannot open.
    ///
    /// The answer changes as registration lands — the btw fork is built with
    /// no MCP tool, so its table starts empty and gains `select_tools` the
    /// moment a server registers something it may load (the assertion in
    /// `should_keep_the_btw_tool_table_empty_when_an_mcp_server_registers_late`
    /// is about as many loads as the model could actually make).
    fn is_a_tool_loadable(&self) -> bool {
        self.mcp_tools.iter().any(|(name, entry)| {
            !entry.loaded
                && !self.is_resident_server(&entry.server)
                && (!self.enabled_tools_explicit
                    || self
                        .enabled_tools
                        .iter()
                        .any(|enabled| whitelist_entry_matches(enabled, name)))
        })
    }

    /// Register a builtin tool.
    pub fn register_builtin(&mut self, tool: Arc<dyn Tool>) {
        self.builtin_tools.insert(tool.name().to_string(), tool);
        self.recompute_table();
    }

    /// Register a user tool (RPC-backed).
    ///
    /// TS `profile.addActiveTool` parity: under the unrestricted default
    /// ([`enable_all_registered`](Self::enable_all_registered)) the new
    /// name enters the active set immediately, so the tool is visible to
    /// the LLM without an explicit opt-in (F22). Under an explicit
    /// whitelist the name stays out — the user pinned the visible set and
    /// a late registration must not widen it.
    pub fn register_user_tool(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name().to_string();
        self.user_tools.insert(name.clone(), tool);
        if !self.enabled_tools_explicit && !self.enabled_tools.contains(&name) {
            self.enabled_tools.push(name);
        }
        self.recompute_table();
    }

    /// Enable or disable a registered user tool by name (the management
    /// write face behind `tool.setUserToolEnabled`).
    ///
    /// Enabling adds the name to the active set (a no-op in the
    /// unrestricted default, an explicit widening under a whitelist);
    /// disabling removes it — the tool stays registered in `user_tools`
    /// and resolvable via [`find_tool`](Self::find_tool), it just leaves
    /// the LLM-visible table. Returns whether the tool is registered; an
    /// unknown name changes nothing.
    pub fn set_user_tool_enabled(&mut self, name: &str, enabled: bool) -> bool {
        if !self.user_tools.contains_key(name) {
            return false;
        }
        if enabled {
            if !self.enabled_tools.iter().any(|n| n == name) {
                self.enabled_tools.push(name.to_string());
            }
        } else {
            self.enabled_tools.retain(|n| n != name);
        }
        self.recompute_table();
        true
    }

    /// Enable or disable a registered builtin tool by name (the write face
    /// behind mode-gated capabilities like `collaboration.enter` /
    /// `collaboration.exit`).
    ///
    /// Mirrors [`set_user_tool_enabled`](Self::set_user_tool_enabled):
    /// disabling adds the name to `builtin_disabled` and removes it from
    /// the active set; enabling removes it from `builtin_disabled` and
    /// adds it to the active set. Either way the tool stays registered in
    /// `builtin_tools` and resolvable via [`find_tool`](Self::find_tool).
    /// Returns whether the tool is registered; an unknown name changes
    /// nothing.
    pub fn set_builtin_tool_enabled(&mut self, name: &str, enabled: bool) -> bool {
        if !self.builtin_tools.contains_key(name) {
            return false;
        }
        if enabled {
            self.builtin_disabled.remove(name);
            if !self.enabled_tools.iter().any(|n| n == name) {
                self.enabled_tools.push(name.to_string());
                // Keep the active set sorted: `enabled_tools()` feeds the
                // ToolsDiffInjector announcement text, and a mid-session
                // toggle would otherwise announce the re-enabled tools in
                // insertion order while the initial announcement is sorted.
                self.enabled_tools.sort();
            }
        } else {
            self.builtin_disabled.insert(name.to_string());
            self.enabled_tools.retain(|n| n != name);
        }
        self.recompute_table();
        true
    }

    /// Remove a user-registered tool by name. Returns `true` if removed.
    pub fn remove_user_tool(&mut self, name: &str) -> bool {
        if self.user_tools.remove(name).is_some() {
            // Also remove from enabled_tools if present.
            self.enabled_tools.retain(|n| n != name);
            self.recompute_table();
            true
        } else {
            false
        }
    }

    /// Register an MCP tool.
    pub fn register_mcp_tool(&mut self, server: String, tool: Arc<dyn Tool>) {
        let name = tool.name().to_string();
        self.mcp_tools.insert(
            name,
            McpToolEntry {
                server,
                tool,
                loaded: false,
            },
        );
        self.recompute_table();
    }

    /// Remove all MCP tools belonging to the given server.
    ///
    /// Returns the number of tool entries that were actually removed.
    pub fn remove_mcp_tools_by_server(&mut self, server: &str) -> usize {
        let before = self.mcp_tools.len();
        self.mcp_tools.retain(|_, entry| entry.server != server);
        let removed = before - self.mcp_tools.len();
        if removed > 0 {
            self.recompute_table();
        }
        removed
    }

    /// Set the enabled tools list (from profile/config).
    ///
    /// Marks the list as an explicit whitelist: MCP tool names not in the
    /// list are kept out of the tool table (see
    /// `recompute_table`).
    pub fn set_active_tools(&mut self, tools: Vec<String>) {
        self.enabled_tools = tools;
        self.enabled_tools_explicit = true;
        self.recompute_table();
    }

    /// Enable all registered builtin and user tools.
    ///
    /// Called when no explicit `enabled_tools` list is provided (i.e. the
    /// profile/config sets it to `None`), meaning "all registered tools are
    /// enabled". MCP tools are not included here because they are handled
    /// separately by `recompute_table` — the
    /// whitelist flag stays off so late MCP registrations are admitted.
    pub fn enable_all_registered(&mut self) {
        // Mode-gated builtins (builtin_disabled) stay out of the active
        // set: "all registered tools" means all tools the host has not
        // explicitly mode-gated away.
        let mut names: Vec<String> = self
            .builtin_tools
            .keys()
            .filter(|name| !self.builtin_disabled.contains(*name))
            .cloned()
            .collect();
        names.extend(self.user_tools.keys().cloned());
        // Deterministic order: `enabled_tools()` feeds the ToolsDiffInjector
        // announcement text, so an unsorted HashMap iteration order would
        // change the injected message across processes and thrash the
        // provider-side prompt cache.
        names.sort();
        self.enabled_tools = names;
        self.enabled_tools_explicit = false;
        self.recompute_table();
    }

    /// Whether `name` is an actively enabled tool.
    ///
    /// Both activation paths — the explicit whitelist
    /// ([`set_active_tools`](Self::set_active_tools)) and the full set
    /// ([`enable_all_registered`](Self::enable_all_registered)) — populate
    /// `enabled_tools`, so `contains` is the activation verdict. The Agent
    /// tool's background gate (B1 D-50) reads this to decide whether
    /// `run_in_background` is available (TS parity: background dispatch
    /// requires TaskList + TaskOutput + TaskStop to all be active).
    pub fn is_tool_active(&self, name: &str) -> bool {
        self.enabled_tools
            .iter()
            .any(|enabled| whitelist_tool_names_equivalent(enabled, name))
    }

    /// Set disclosure mode.
    pub fn set_disclosure(&mut self, enabled: bool) {
        self.disclosure_enabled = enabled;
        if !enabled {
            self.mcp_unified_facade = false;
        }
        self.recompute_table();
    }

    /// Set the resident MCP servers (the `[progressive-disclosure]
    /// resident_servers` tier): every tool of a listed server joins the table
    /// as if loaded. Applied at agent creation from the config; kept as a
    /// live setter so the tier is rebuild state, not a registration-time
    /// instruction.
    pub fn set_resident_servers(&mut self, servers: Vec<String>) {
        self.resident_servers = servers;
        self.recompute_table();
    }

    /// Apply the whole `[progressive-disclosure]` tier (the disclosure switch
    /// plus the resident-server list) in one rebuild.
    pub fn apply_disclosure_tier(&mut self, tier: &crate::config::ProgressiveDisclosureConfig) {
        self.disclosure_enabled = tier.enabled;
        self.resident_servers = tier.resident_servers.clone();
        self.mcp_unified_facade = tier.enabled && tier.mcp_unified_facade;
        self.recompute_table();
    }

    /// Resolve `(namespace, local_tool_name)` to the qualified MCP registry key.
    pub fn resolve_mcp_qualified_name(&self, namespace: &str, local_tool: &str) -> Option<String> {
        let expected = mcp_naming::qualify_tool_name(namespace, local_tool);
        if self.mcp_tools.contains_key(&expected) {
            return Some(expected);
        }
        for (qualified, entry) in &self.mcp_tools {
            if entry.server == namespace
                && qualified
                    .rsplit_once("__")
                    .is_some_and(|(_, tail)| tail == local_tool)
            {
                return Some(qualified.clone());
            }
        }
        None
    }

    /// Snapshot of MCP entries for catalogue tools (server id + tool handle).
    pub fn mcp_tool_entries_snapshot(&self) -> Vec<(String, McpToolEntry)> {
        self.mcp_tools
            .iter()
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect()
    }

    /// Lookup MCP tool for façade execution (intentionally bypasses table membership).
    pub fn find_mcp_tool_for_facade_execution(&self, qualified: &str) -> Option<Arc<dyn Tool>> {
        if self.loadable_state(qualified) == LoadableState::Absent {
            return None;
        }
        self.mcp_tools
            .get(qualified)
            .map(|entry| Arc::clone(&entry.tool))
    }

    /// Actionable miss text for unknown namespace/tool pairs.
    pub fn suggest_call_dynamic_tool_miss(&self, namespace: &str, local_tool: &str) -> String {
        let mut servers: Vec<String> = self.mcp_tools.values().map(|e| e.server.clone()).collect();
        servers.sort();
        servers.dedup();
        if !servers.iter().any(|s| s == namespace) {
            return format!(
                "Unknown namespace \"{namespace}\". Connected MCP namespaces: {}. \
                 Call GetDynamicTools to list tools, then CallDynamicTool with the correct \
                 `namespace` and `toolName` — do not call bare tool names or qualified mcp__ keys.",
                if servers.is_empty() {
                    "(none)".to_string()
                } else {
                    servers.join(", ")
                }
            );
        }
        let locals: Vec<String> = self
            .mcp_tools
            .iter()
            .filter(|(_, e)| e.server == namespace)
            .filter_map(|(q, _)| q.rsplit_once("__").map(|(_, t)| t.to_string()))
            .collect();
        format!(
            "Unknown tool \"{local_tool}\" in namespace \"{namespace}\". Examples in this \
             namespace: {}. Call GetDynamicTools with `namespace` and `toolName` for the schema, \
             then CallDynamicTool — not bare names or mcp__ qualified keys.",
            locals
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// Find a single MCP match by local tool name across namespaces (for intercept hints).
    /// MCP server id for a qualified registry key, if registered.
    pub fn mcp_server_for_qualified(&self, qualified: &str) -> Option<String> {
        self.mcp_tools
            .get(qualified)
            .map(|entry| entry.server.clone())
    }

    /// Find MCP server ids that expose a tool under the given local name.
    pub fn find_mcp_servers_for_local_tool(&self, local_tool: &str) -> Vec<String> {
        let mut servers: Vec<String> = self
            .mcp_tools
            .iter()
            .filter(|(q, _)| q.rsplit_once("__").is_some_and(|(_, t)| t == local_tool))
            .map(|(_, e)| e.server.clone())
            .collect();
        servers.sort();
        servers.dedup();
        servers
    }

    /// Mark an MCP tool as loaded (via `select_tools`).
    pub fn load_mcp_tool(&mut self, name: &str) {
        if let Some(entry) = self.mcp_tools.get_mut(name) {
            entry.loaded = true;
        }
        if !self.loaded_mcp_tools.contains(&name.to_string()) {
            self.loaded_mcp_tools.push(name.to_string());
        }
        self.recompute_table();
    }

    /// Drop every loaded MCP tool from the journal and the entries — the
    /// compaction boundary's reset (US6.3④).
    ///
    /// A load is a claim about the model's reachable tool surface, and its
    /// justification lives in the conversation that convinced the model to
    /// make it. Compaction replaces that conversation with a summary, so the
    /// claim would survive its own evidence: the model would keep spending
    /// table bytes on tools whose reason to be there it can no longer see,
    /// and could no longer find its way back to a tool it dropped. The reset
    /// returns the registry to the session-start shape (everything deferred,
    /// `select_tools` is the way in), so the model re-searches against the
    /// context it actually holds.
    ///
    /// Residency is unaffected, and this is the documented reason: a resident
    /// tool's `loaded` flag stays `false` (residency is a config tier, not a
    /// load — see [`recompute_table`](Self::recompute_table)), so clearing
    /// load state leaves its table membership exactly as the config puts it.
    pub fn reset_disclosure_loads(&mut self) {
        self.disclosure_epoch = self.disclosure_epoch.wrapping_add(1);
        self.loaded_mcp_tools.clear();
        let mut changed = false;
        for entry in self.mcp_tools.values_mut() {
            changed |= std::mem::replace(&mut entry.loaded, false);
        }
        if changed {
            self.recompute_table();
        }
    }

    /// The load journal, in load order — every MCP tool a `select_tools` call
    /// loaded, as this registry currently accounts for it.
    ///
    /// This is the state that OUTLIVES a turn: a turn runs on its own
    /// registry view and replays the names it loaded into the agent's
    /// registry when it ends ([`replay_disclosure_loads`](Self::replay_disclosure_loads)),
    /// so the next turn opens with the loads the previous one made.
    pub fn disclosure_load_journal(&self) -> &[String] {
        &self.loaded_mcp_tools
    }

    /// This registry's compaction generation: bumped by every
    /// [`reset_disclosure_loads`](Self::reset_disclosure_loads). A holder of
    /// a snapshot records it up front and compares at write-back time — a
    /// changed value means the snapshot's baseline was invalidated.
    pub fn disclosure_epoch(&self) -> u64 {
        self.disclosure_epoch
    }

    /// Replay another view's load journal onto this registry.
    ///
    /// Names are replayed one by one through [`load_mcp_tool`](Self::load_mcp_tool)
    /// rather than copied wholesale: a turn's view is a snapshot, and the
    /// agent registry may have gained or lost servers meanwhile. A name this
    /// registry does not hold is SKIPPED — its server never connected here
    /// or has since disconnected — so nothing is invented, nothing delivered
    /// by the host is overwritten, and a long-lived session's journal cannot
    /// accumulate loads for servers that no longer exist.
    pub fn replay_disclosure_loads(&mut self, names: &[String]) {
        for name in names {
            if !self.mcp_tools.contains_key(name) || self.loaded_mcp_tools.contains(name) {
                continue;
            }
            self.load_mcp_tool(name);
        }
    }

    /// Why a name the registry holds is not in the table — `None` when the
    /// registry cannot hold it at all (the caller's not-found branch).
    ///
    /// The three answers are disjoint by construction, in this order:
    ///
    /// 1. [`LoadableState::Unloaded`] — on offer to `select_tools` right now,
    ///    so a load is all that stands between the model and the tool;
    /// 2. denial — the explicit active set never admitted the name, or a
    ///    mode-gated builtin (`builtin_disabled`) answered to it: no load
    ///    can admit it, only the user or the host can;
    /// 3. otherwise [`OffTableReason::Unavailable`] — registered somewhere the
    ///    table never draws from: a shadowed name, or an MCP entry whose
    ///    server is not on this turn's list (a server that reconnected with
    ///    fewer tools, or a tool the server itself switched off).
    pub fn off_table_reason(&self, name: &str) -> Option<OffTableReason> {
        match self.loadable_state(name) {
            LoadableState::InTable => None,
            LoadableState::Unloaded => Some(OffTableReason::NotLoaded),
            LoadableState::Absent => {
                let registered = self.builtin_tools.contains_key(name)
                    || self.user_tools.contains_key(name)
                    || self.mcp_tools.contains_key(name);
                if !registered {
                    return None;
                }
                if self.builtin_disabled.contains(name) {
                    return Some(OffTableReason::PolicyDenied);
                }
                if self.enabled_tools_explicit && !self.enabled_tools.iter().any(|n| n == name) {
                    return Some(OffTableReason::PolicyDenied);
                }
                Some(OffTableReason::Unavailable)
            }
        }
    }

    /// Find a tool by name (builtin → user → MCP).
    ///
    /// On a frozen view ([`with_frozen_table`](Self::with_frozen_table)) the
    /// answer is further restricted to the turn's table: the model is only
    /// answered from what it was shown, so a tool registered after the
    /// request went out does not resolve to a call the model never saw.
    pub fn find_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        let name = resolve_builtin_lookup_name(name);
        if !self.is_served(name) {
            return None;
        }
        if let Some(tool) = self.builtin_tools.get(name) {
            return Some(Arc::clone(tool));
        }
        if let Some(tool) = self.user_tools.get(name) {
            return Some(Arc::clone(tool));
        }
        if let Some(entry) = self.mcp_tools.get(name) {
            return Some(Arc::clone(&entry.tool));
        }
        None
    }

    /// Which registry owns `name`'s execution, in [`find_tool`](Self::find_tool)
    /// order (builtin → user → MCP) — `None` when no registry holds the name
    /// or, on a frozen view, when the turn's table does not list it.
    ///
    /// The cancellation confession factory classifies from this rather than
    /// from the name's spelling: the registry that will actually run the tool
    /// is the engine's own operation record, not an inference about the tool.
    pub fn execution_origin(&self, name: &str) -> Option<ExecutionOrigin> {
        let name = resolve_builtin_lookup_name(name);
        if !self.is_served(name) {
            return None;
        }
        if self.builtin_tools.contains_key(name) {
            Some(ExecutionOrigin::Builtin)
        } else if self.user_tools.contains_key(name) {
            Some(ExecutionOrigin::User)
        } else if self.mcp_tools.contains_key(name) {
            Some(ExecutionOrigin::Mcp)
        } else {
            None
        }
    }

    /// Get the tool definitions for the LLM call.
    ///
    /// Returns a clone of the precomputed table. The table is rebuilt eagerly
    /// on every mutation (register/unregister/set_active_tools/set_disclosure/
    /// load_mcp_tool), so this is O(n) clone with no sorting or filtering.
    ///
    /// See `ToolManager::recompute_table` for the build logic.
    pub fn loop_tools(&self) -> Vec<ToolDefinition> {
        match &self.frozen_table {
            Some(frozen) => frozen.names.as_ref().clone(),
            None => self.cached_table.clone(),
        }
    }

    /// Project the tool table for the LLM request on this step.
    ///
    /// `native = false` is the fallback-tier view (same as [`loop_tools`](Self::loop_tools)
    /// on a live registry). `native = true` is the native defer_loading view:
    /// under progressive disclosure every eligible MCP tool is a row (unloaded
    /// ones carry [`ToolDefinition::deferred`]). Disclosure off or `native =
    /// false` both yield the fallback view.
    pub fn projected_tools(&self, native: bool) -> Vec<ToolDefinition> {
        if !native || !self.disclosure_enabled {
            return self.loop_tools();
        }
        self.definitions_for_row_names(&self.table_row_names(true))
    }

    /// List all registered tool names (for debugging/inspection).
    pub fn all_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.builtin_tools.keys().cloned().collect();
        names.extend(self.user_tools.keys().cloned());
        names.extend(self.mcp_tools.keys().cloned());
        names.sort();
        names
    }

    /// The user-tool management read face (`tool.listUserTools`): every
    /// registered user tool with its registration payload and current
    /// visibility to the LLM (whether the name is in the active set).
    /// Sorted by name for determinism, like the visible table itself.
    pub fn user_tools_info(&self) -> Vec<UserToolInfo> {
        let mut infos: Vec<UserToolInfo> = self
            .user_tools
            .iter()
            .map(|(name, tool)| UserToolInfo {
                name: name.clone(),
                description: tool.description().to_string(),
                parameters: tool.parameters().clone(),
                enabled: self.enabled_tools.iter().any(|n| n == name),
            })
            .collect();
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        infos
    }

    /// Every registered user tool's Arc, for the subagent inheritance face
    /// (B4 T5, D-47 — TS `inheritUserTools`): the caller re-registers these
    /// handles on the child's ToolManager before the child's turn starts.
    pub fn user_tools_snapshot(&self) -> Vec<Arc<dyn crate::tool::Tool>> {
        self.user_tools.values().cloned().collect()
    }

    /// Every registered MCP tool's Arc, for the lazy subagent hydration face
    /// (ADR-006/ADR-017): MCP tools reach agents only through the engine's
    /// live fan-out sites, which iterate LIVE agents — a dormant child
    /// misses every registration that lands between the resume and its
    /// hydration. The hydrator re-registers the parent's CURRENT set (the
    /// entry's `server` tag re-keys the same qualified name
    /// [`register_mcp_tool`](Self::register_mcp_tool) uses), so the woken
    /// child sees the same effective MCP surface a live spawn holds.
    pub fn mcp_tools_snapshot(&self) -> Vec<(String, Arc<dyn crate::tool::Tool>)> {
        self.mcp_tools
            .iter()
            .map(|(name, entry)| (name.clone(), Arc::clone(&entry.tool)))
            .collect()
    }

    /// Get the number of builtin tools.
    pub fn builtin_count(&self) -> usize {
        self.builtin_tools.len()
    }

    /// Get the number of user tools.
    pub fn user_count(&self) -> usize {
        self.user_tools.len()
    }

    /// Get the number of MCP tools.
    pub fn mcp_count(&self) -> usize {
        self.mcp_tools.len()
    }

    /// Get a reference to the enabled tools list.
    pub fn enabled_tools(&self) -> &[String] {
        &self.enabled_tools
    }

    /// Whether progressive disclosure is active.
    pub fn disclosure_enabled(&self) -> bool {
        self.disclosure_enabled
    }

    /// The resident MCP servers currently in force (the
    /// `[progressive-disclosure] resident_servers` tier) — the read face the
    /// session-info projection reports.
    pub fn resident_servers(&self) -> &[String] {
        &self.resident_servers
    }

    /// The names of every resident server's tools currently in the table —
    /// the read face the tools-diff announcement's "already visible from the
    /// start" set is built from.
    ///
    /// A resident tool is a table member from registration with its `loaded`
    /// flag still `false` (residency is a config tier, not a load), so it is
    /// in neither the deferred catalog nor [`loadable_dynamic_tool_names`]:
    /// without seeding it as announced, the diff would read its first sighting
    /// as a brand-new tool and publish a false `<tools_added>` line.
    ///
    /// Sorted, and whitelist-filtered exactly like the table's resident
    /// segment — a resident tool the profile never admitted is not a table
    /// member, so it must not count as visible either.
    ///
    /// [`loadable_dynamic_tool_names`]: Self::loadable_dynamic_tool_names
    pub fn resident_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .mcp_tools
            .iter()
            .filter(|(name, entry)| {
                self.is_resident_server(&entry.server)
                    && (!self.enabled_tools_explicit
                        || self
                            .enabled_tools
                            .iter()
                            .any(|enabled| whitelist_entry_matches(enabled, name)))
            })
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }

    /// The disclosure verdict for `name` — the read face `select_tools`
    /// decides from (see [`LoadableState`]).
    ///
    /// The answer is derived from the same state [`loop_tools`](Self::loop_tools)
    /// serves, so "loadable" and "already visible" cannot disagree with the
    /// table the model was handed:
    ///
    /// - a table member is [`LoadableState::InTable`] (a load would move
    ///   nothing, and saying "loadable" would be a lie for a builtin);
    /// - otherwise an MCP entry `find_tool` actually resolves to, admitted by
    ///   an explicit whitelist when one is set, is [`LoadableState::Unloaded`];
    /// - anything else — absent, whitelisted away, or shadowed by a
    ///   builtin/user tool — is [`LoadableState::Absent`].
    ///
    /// The shadowing case matters, and it is a **mode-gate** concern, not a
    /// "the model could not call it" one: when a mode-gated builtin
    /// (`builtin_disabled`, e.g. the collaboration tools) shares its name with
    /// an unloaded MCP entry, `resolves_to_mcp` returns `false`. A bare
    /// `mcp_tools.contains_key` test would mark the name loadable, and then
    /// `load_mcp_tool` would append the name to the load journal: the table row
    /// that appears resolves back to the gated builtin (that is what `find_tool`
    /// returns for the name), so the host's gate is walked straight past. The
    /// `resolves_to_mcp` conjunct is what makes this name `Absent` instead.
    pub fn loadable_state(&self, name: &str) -> LoadableState {
        if self
            .cached_table
            .iter()
            .any(|definition| definition.name == name)
        {
            return LoadableState::InTable;
        }
        if !self.resolves_to_mcp(name) {
            return LoadableState::Absent;
        }
        if self.enabled_tools_explicit
            && !self
                .enabled_tools
                .iter()
                .any(|enabled| whitelist_entry_matches(enabled, name))
        {
            return LoadableState::Absent;
        }
        LoadableState::Unloaded
    }

    /// The loadable dynamic (MCP) tool names — the announcement's **name
    /// snapshot** (TS `loadableDynamicToolNames` parity, ADR-3-R2): enabled
    /// MCP tools whether loaded or not, whitelist-admitted, sorted.
    ///
    /// It plays two roles in one list, and they are different from the
    /// catalog's:
    ///
    /// - it is the pool a `<tools_added>` / `<tools_removed>` diff is drawn
    ///   from, so a name leaving it is announced as removed;
    /// - it is the **first** argument of [`ToolsDiffInjector::new`] (the
    ///   catalog is the second), i.e. the candidate set that diff filters
    ///   against what the history's announcements already cover — including a
    ///   catalog line's names, once folding has recorded them.
    ///
    /// Unlike [`deferred_catalog_by_server`] it keeps **loaded** tools: a load
    /// moves a tool into the request's table, it does not take it out of the
    /// available set, and reading a load as a removal would tell the model a
    /// tool it can call no longer exists. The catalog, by contrast, lists only
    /// still-deferred tools because a loaded one already ships its full
    /// definition and needs no directory entry.
    ///
    /// Only meaningful in disclosure mode — otherwise every MCP tool is a
    /// static-table member with its full definition in each request, and
    /// nothing is announced at all.
    ///
    /// [`ToolsDiffInjector::new`]: crate::turn_flow::injection::ToolsDiffInjector::new
    /// [`deferred_catalog_by_server`]: Self::deferred_catalog_by_server
    /// Local MCP tool segment for model-facing announcements when the unified
    /// façade is on (qualified registry keys stay internal).
    pub fn mcp_model_local_tool_name(&self, qualified: &str) -> String {
        qualified
            .rsplit_once("__")
            .map(|(_, tail)| tail.to_string())
            .unwrap_or_else(|| qualified.to_string())
    }

    fn mcp_model_face_name(&self, qualified: &str) -> String {
        if self.mcp_unified_facade_active() {
            self.mcp_model_local_tool_name(qualified)
        } else {
            qualified.to_string()
        }
    }

    pub fn loadable_dynamic_tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.mcp_tools.keys().cloned().collect();
        if self.enabled_tools_explicit {
            names.retain(|qualified| {
                self.enabled_tools
                    .iter()
                    .any(|enabled| whitelist_entry_matches(enabled, qualified))
            });
        }
        names = names
            .into_iter()
            .map(|qualified| self.mcp_model_face_name(&qualified))
            .collect();
        names.sort();
        names
    }

    /// The deferred catalog, bucketed by the MCP server that provides each
    /// tool — the first-turn announcement's material (US6.2: one line per
    /// server, not one line per tool).
    ///
    /// Each row is `(server, tool names)`, listing only the server's
    /// **unloaded and non-resident** tools: a loaded tool, and a resident
    /// server's tool, already ship their full definition in the request's
    /// table, so re-announcing them would hand the model the same name twice
    /// in two different shapes.
    ///
    /// Both orderings are deterministic and independent of any `HashMap`'s
    /// iteration order — the announcement is prompt-prefix material, so its
    /// bytes must not differ between two processes holding the same tools:
    /// servers are ordered by name, and each server's tools are ordered by
    /// name. (Registration order is deliberately not used: `mcp_tools` and the
    /// MCP config's server map are both `HashMap`s, so a registration journal
    /// would only freeze one process's hash order into the announcement and
    /// make it un-reproducible elsewhere.)
    ///
    /// The whitelist filter matches [`loadable_dynamic_tool_names`], so the
    /// catalog never names a tool the loader would then refuse.
    ///
    /// [`loadable_dynamic_tool_names`]: Self::loadable_dynamic_tool_names
    pub fn deferred_catalog_by_server(&self) -> Vec<(String, Vec<String>)> {
        // With disclosure off nothing is deferred: every MCP tool is a static
        // table member, so there is no directory to publish. Stated here as
        // well as at the call site (`turn_flow` only registers the injector
        // when disclosure is on) so the accessor cannot hand out announcement
        // material for a session that has no announcements.
        if !self.disclosure_enabled {
            return Vec::new();
        }
        let mut by_server: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (name, entry) in &self.mcp_tools {
            if entry.loaded || self.is_resident_server(&entry.server) {
                continue;
            }
            if self.enabled_tools_explicit
                && !self
                    .enabled_tools
                    .iter()
                    .any(|enabled| whitelist_entry_matches(enabled, name))
            {
                continue;
            }
            by_server
                .entry(entry.server.as_str())
                .or_default()
                .push(name.as_str());
        }
        by_server
            .into_iter()
            .map(|(server, mut names)| {
                names.sort_unstable();
                (
                    server.to_string(),
                    names
                        .into_iter()
                        .map(|q| self.mcp_model_face_name(q))
                        .collect(),
                )
            })
            .collect()
    }
}

impl Default for ToolManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether one explicit-whitelist entry admits `tool_name`.
///
/// Mirrors the TS v2 activation policy (`agent-core-v2`'s `isToolActive`):
/// an exact entry matches any tool by name; a trailing-`*` glob entry admits
/// only names its prefix covers. Glob patterns are `mcp__`-anchored by
/// construction — `mcp__*` (every server) and `mcp__<server>__*` (one
/// server) are the only pattern families the profile wire uses — so a
/// pattern can never widen a builtin tool's visibility.
fn whitelist_entry_matches(entry: &str, tool_name: &str) -> bool {
    if whitelist_tool_names_equivalent(entry, tool_name) {
        return true;
    }
    let Some(prefix) = entry.strip_suffix('*') else {
        return false;
    };
    prefix.starts_with("mcp__") && tool_name.starts_with(prefix)
}

impl std::fmt::Debug for ToolManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolManager")
            .field("builtin_count", &self.builtin_tools.len())
            .field("user_count", &self.user_tools.len())
            .field("mcp_count", &self.mcp_tools.len())
            .field("enabled_tools", &self.enabled_tools)
            .field("disclosure_enabled", &self.disclosure_enabled)
            .field("loaded_mcp_tools", &self.loaded_mcp_tools)
            .field("disclosure_epoch", &self.disclosure_epoch)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::error::EngineResult;
    use crate::tool::ToolExecution;

    /// A minimal named tool for whitelist tests — registered only, never
    /// executed.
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
            "stub tool for whitelist tests"
        }

        fn parameters(&self) -> &serde_json::Value {
            &self.parameters
        }

        fn resolve_execution(&self, _input: serde_json::Value) -> EngineResult<ToolExecution> {
            unreachable!("the whitelist tests never execute the stub tool")
        }
    }

    fn loop_names(manager: &ToolManager) -> Vec<String> {
        manager
            .loop_tools()
            .into_iter()
            .map(|def| def.name)
            .collect()
    }

    fn manager_with_tools() -> ToolManager {
        let mut manager = ToolManager::new();
        manager.register_builtin(StubTool::new("Read"));
        manager.register_mcp_tool(
            "github".to_string(),
            StubTool::new("mcp__github__get_issue"),
        );
        manager.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__post"));
        manager
    }

    /// Given an explicit whitelist carrying the every-server MCP glob,
    /// When MCP tools from several servers are registered,
    /// Then every server's tools are admitted alongside the exact names.
    #[test]
    fn should_admit_every_mcp_tool_when_the_whitelist_carries_the_mcp_glob() {
        let mut manager = manager_with_tools();
        manager.set_active_tools(vec!["Read".to_string(), "mcp__*".to_string()]);

        let names = loop_names(&manager);

        assert!(names.contains(&"Read".to_string()));
        assert!(names.contains(&"mcp__github__get_issue".to_string()));
        assert!(names.contains(&"mcp__slack__post".to_string()));
    }

    /// Given an explicit whitelist naming one server's glob,
    /// When MCP tools from several servers are registered,
    /// Then only the named server's tools are admitted.
    #[test]
    fn should_admit_only_the_named_server_tools_when_the_whitelist_scopes_one_server() {
        let mut manager = manager_with_tools();
        manager.set_active_tools(vec!["Read".to_string(), "mcp__github__*".to_string()]);

        let names = loop_names(&manager);

        assert!(names.contains(&"mcp__github__get_issue".to_string()));
        assert!(!names.contains(&"mcp__slack__post".to_string()));
    }

    /// Given an explicit whitelist with no MCP entry at all,
    /// When MCP tools are registered,
    /// Then they stay out of the tool table (a late server connect cannot
    /// widen a restricted set).
    #[test]
    fn should_exclude_mcp_tools_when_the_whitelist_has_no_mcp_entry() {
        let mut manager = manager_with_tools();
        manager.set_active_tools(vec!["Read".to_string()]);

        let names = loop_names(&manager);

        assert!(names.contains(&"Read".to_string()));
        assert!(!names.contains(&"mcp__github__get_issue".to_string()));
        assert!(!names.contains(&"mcp__slack__post".to_string()));
    }

    /// Given an explicit whitelist naming one MCP tool by its full name,
    /// When that tool and others are registered,
    /// Then exactly the named tool is admitted (the exact form still works).
    #[test]
    fn should_admit_an_exact_mcp_tool_entry_by_full_name() {
        let mut manager = manager_with_tools();
        manager.set_active_tools(vec!["mcp__github__get_issue".to_string()]);

        let names = loop_names(&manager);

        assert!(names.contains(&"mcp__github__get_issue".to_string()));
        assert!(!names.contains(&"mcp__slack__post".to_string()));
    }

    /// Given a mode-gated builtin registered disabled and an explicit
    /// whitelist that does not name it,
    /// When the host toggles the mode on,
    /// Then the tool enters the table — the host's mode gate is authoritative
    /// and the profile whitelist does not fight it.
    #[test]
    fn should_expose_a_mode_gated_tool_when_the_host_enables_it_under_an_explicit_whitelist() {
        let mut manager = ToolManager::new();
        manager.register_builtin(StubTool::new("CollaborationStart"));
        manager.set_builtin_tool_enabled("CollaborationStart", false);
        manager.set_active_tools(vec!["Read".to_string()]);
        assert!(
            !loop_names(&manager).contains(&"CollaborationStart".to_string()),
            "the mode-gated tool stays hidden while its mode is off"
        );

        manager.set_builtin_tool_enabled("CollaborationStart", true);

        assert!(
            loop_names(&manager).contains(&"CollaborationStart".to_string()),
            "the host's mode toggle widens the table past the whitelist"
        );
    }

    /// Given progressive disclosure is on with every registered tool
    /// enabled,
    /// When MCP tools are loaded one after another,
    /// Then the rows the table already carried keep their positions and the
    /// loaded tools append in load order — a load extends the table's tail
    /// instead of re-sorting it, so the provider's cached prefix survives.
    #[test]
    fn should_append_loaded_tools_in_load_order_without_reordering_the_stable_core() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Write"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Read"));
        tm.enable_all_registered();
        tm.set_disclosure(true);
        let before = tm
            .loop_tools()
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>();
        tm.load_mcp_tool("Write");
        tm.load_mcp_tool("Read");
        let after = tm
            .loop_tools()
            .iter()
            .map(|d| d.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(&after[..before.len()], &before[..]);
        assert_eq!(after[before.len()..], ["Write", "Read"]);
    }

    /// Given progressive disclosure is on with `select_tools` registered and
    /// one MCP tool still deferred,
    /// When that tool is loaded,
    /// Then `select_tools` stays pinned at the stable core's tail — the
    /// append segment starts after it, so loading a tool never moves the
    /// disclosure entry point.
    ///
    /// A second MCP tool stays unloaded on purpose: with the pin's new
    /// precondition (something must be loadable), a second deferred tool keeps
    /// the entry point in the table across the load — the state this test is
    /// about. Loading the *last* loadable tool drops the pin, which is a
    /// separate, deliberate behavior (`is_a_tool_loadable`).
    #[test]
    fn should_pin_facade_entry_tools_and_hide_qualified_mcp_rows_when_unified_facade_is_on() {
        let mut tm = ToolManager::new();
        tm.apply_disclosure_tier(&crate::config::ProgressiveDisclosureConfig {
            enabled: true,
            resident_servers: Vec::new(),
            mcp_unified_facade: true,
        });
        tm.register_builtin(StubTool::new("GetDynamicTools"));
        tm.register_builtin(StubTool::new("CallDynamicTool"));
        tm.register_builtin(StubTool::new("Echo"));
        let qualified = mcp_naming::qualify_tool_name("atlassian", "jira_get_issue");
        tm.register_mcp_tool("atlassian".to_string(), StubTool::new(&qualified));
        tm.enable_all_registered();
        let names = loop_names(&tm);
        assert_eq!(
            names,
            vec![
                "Echo".to_string(),
                "GetDynamicTools".to_string(),
                "CallDynamicTool".to_string(),
            ]
        );
        assert!(!names.iter().any(|n| n.starts_with("mcp__")));
        assert!(!names.iter().any(|n| n == "select_tools"));
        let catalog = tm.deferred_catalog_by_server();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].0, "atlassian");
        assert_eq!(catalog[0].1, vec!["jira_get_issue".to_string()]);
    }

    #[test]
    fn should_hide_facade_entry_tools_when_disclosure_is_on_but_unified_facade_is_off() {
        let mut tm = ToolManager::new();
        tm.apply_disclosure_tier(&crate::config::ProgressiveDisclosureConfig {
            enabled: true,
            resident_servers: Vec::new(),
            mcp_unified_facade: false,
        });
        tm.register_builtin(StubTool::new("GetDynamicTools"));
        tm.register_builtin(StubTool::new("CallDynamicTool"));
        tm.register_builtin(StubTool::new("select_tools"));
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("mcp__s__tool"));
        tm.enable_all_registered();
        let names = loop_names(&tm);
        assert!(names.contains(&"select_tools".to_string()));
        assert!(
            !names
                .iter()
                .any(|n| n == "GetDynamicTools" || n == "CallDynamicTool")
        );
    }

    #[test]
    fn should_keep_select_tools_at_the_stable_core_tail_when_a_tool_is_loaded() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("select_tools"));
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Read"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Write"));
        tm.enable_all_registered();
        tm.set_disclosure(true);
        assert_eq!(loop_names(&tm), ["Echo", "select_tools"]);

        tm.load_mcp_tool("Read");

        assert_eq!(loop_names(&tm), ["Echo", "select_tools", "Read"]);
    }

    /// Given progressive disclosure is on and an explicit whitelist names an
    /// MCP tool,
    /// When that tool has not been loaded,
    /// Then it stays out of the table — the whitelist admits a tool, it does
    /// not load one.
    ///
    /// This is the seam where splitting the table into segments changes more
    /// than order: a whitelisted-but-unloaded MCP name used to enter through
    /// the active set and ship as a `deferred` row, so it both bypassed
    /// `select_tools` and occupied a core slot that loading it would later
    /// have to vacate (a re-sort). MCP-resolving names belong to the append
    /// segment only, and under disclosure that segment is loaded-only.
    #[test]
    fn should_keep_an_unloaded_mcp_tool_out_of_the_table_when_the_whitelist_names_it() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Read"));
        tm.set_active_tools(vec!["Echo".to_string(), "Read".to_string()]);
        tm.set_disclosure(true);
        // `select_tools` is not a registered tool here, so it is filtered out
        // of the table by `find_tool` — only the builtin survives.
        assert_eq!(loop_names(&tm), ["Echo"]);

        tm.load_mcp_tool("Read");

        assert_eq!(loop_names(&tm), ["Echo", "Read"]);
    }

    /// Given progressive disclosure is on and an MCP tool has been loaded
    /// via `select_tools`,
    /// When the tool table is rebuilt,
    /// Then the loaded tool carries `deferred = false` — every provider
    /// adapter filters deferred tools out of the request, so a loaded tool
    /// left flagged deferred would be announced yet uncallable.
    #[test]
    fn should_clear_the_deferred_flag_when_an_mcp_tool_is_loaded() {
        let mut manager = ToolManager::new();
        manager.register_builtin(StubTool::new("Echo"));
        manager.register_mcp_tool("server-1".to_string(), StubTool::new("Read"));
        manager.enable_all_registered();
        manager.set_disclosure(true);
        manager.load_mcp_tool("Read");

        let defs = manager.loop_tools();
        let read_def = defs
            .iter()
            .find(|d| d.name == "Read")
            .expect("the loaded MCP tool is in the table");
        assert!(
            !read_def.deferred,
            "loaded tool must not be deferred (adapters filter deferred)"
        );
    }

    /// Given progressive disclosure is on with one loaded and one unloaded MCP
    /// tool,
    /// When the fallback and native projections are compared,
    /// Then only the native view lists the unloaded tool as deferred.
    #[test]
    fn should_include_unloaded_mcp_tools_only_on_the_native_projection_when_disclosure_is_on() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Read"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Write"));
        tm.enable_all_registered();
        tm.set_disclosure(true);
        tm.load_mcp_tool("Write");

        let fallback = tm.projected_tools(false);
        let native = tm.projected_tools(true);

        assert!(
            !fallback.iter().any(|d| d.name == "Read"),
            "fallback tier omits unloaded MCP: {fallback:?}"
        );
        assert_eq!(
            tm.loop_tools()
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            fallback.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            "fallback projection matches loop_tools"
        );

        let read = native
            .iter()
            .find(|d| d.name == "Read")
            .expect("native tier carries every eligible MCP tool");
        assert!(read.deferred, "unloaded MCP is deferred on the native tier");
        let write = native
            .iter()
            .find(|d| d.name == "Write")
            .expect("loaded MCP is in the native table");
        assert!(!write.deferred, "loaded MCP is callable on the native tier");
    }

    /// Given a resident MCP server under progressive disclosure,
    /// When the native projection is built,
    /// Then resident tools are present and never marked deferred.
    #[test]
    fn should_keep_resident_mcp_tools_non_deferred_on_the_native_projection() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("resident-s".to_string(), StubTool::new("Read"));
        tm.enable_all_registered();
        tm.set_disclosure(true);
        tm.set_resident_servers(vec!["resident-s".to_string()]);

        let native = tm.projected_tools(true);
        let read = native
            .iter()
            .find(|d| d.name == "Read")
            .expect("resident tool is a native-tier row");
        assert!(
            !read.deferred,
            "resident tier bypasses deferred even when loaded flag is false"
        );
    }

    /// Given progressive disclosure is on and a builtin tool shares its name
    /// with an unloaded MCP tool,
    /// When the table is built,
    /// Then the builtin is present and carries `deferred = false` — the
    /// shadowing registration is the one `find_tool` would run, so the
    /// unloaded MCP entry's `deferred` state must not leak onto it (every
    /// provider adapter drops deferred rows, which would erase the builtin).
    ///
    /// This is a **guard-rail test**, and its green does not prove the branch
    /// reachable — the branch body is unreachable under the current
    /// two-segment construction (see the note at that predicate). What the
    /// test does prove: the `resolves_to_mcp` conjunct is load-bearing.
    /// Removing it makes the shadowing builtin resolve through the unloaded
    /// MCP entry's flag and turn `deferred`, which this test catches. It also
    /// stands ready for batch 3 Task 7a, whose projection reuses the same
    /// predicate over a wider row source where the branch does fire.
    #[test]
    fn should_not_mark_the_shadowing_builtin_deferred_when_the_mcp_entry_is_unloaded() {
        let mut tm = ToolManager::new();
        // The builtin registers first and under the same name as the MCP
        // tool; `find_tool` resolves builtin → user → MCP, so the builtin wins.
        tm.register_builtin(StubTool::new("Echo"));
        tm.register_mcp_tool("s".to_string(), StubTool::new("Echo"));
        tm.enable_all_registered();
        tm.set_disclosure(true);

        let defs = tm.loop_tools();
        let echo = defs
            .iter()
            .find(|d| d.name == "Echo")
            .expect("the shadowing builtin is in the table");
        assert!(
            !echo.deferred,
            "a builtin shadowing an unloaded MCP name must stay un-deferred"
        );
        // The MCP entry is unloaded and therefore not a table member: exactly
        // one `Echo` row, and it is the builtin's.
        assert_eq!(defs.iter().filter(|d| d.name == "Echo").count(), 1);
    }

    /// Given a glob whitelist entry, When matching non-MCP tool names,
    /// Then it never admits them (patterns are MCP-anchored, builtin
    /// visibility stays exact-name only).
    #[test]
    fn should_never_admit_a_builtin_tool_through_a_glob_pattern() {
        let mut manager = manager_with_tools();
        // A glob entry that would prefix-match nothing; every builtin stays
        // visible only through exact entries.
        manager.set_active_tools(vec!["Rea*".to_string()]);

        assert!(!loop_names(&manager).contains(&"Read".to_string()));
    }

    /// Given unloaded MCP tools on two servers, registered out of name order,
    /// When the deferred catalog is computed,
    /// Then each server is one row, servers and their tools both name-sorted
    /// — the announcement is prompt-prefix material, so its bytes must not
    /// depend on a `HashMap`'s iteration order.
    #[test]
    fn should_bucket_the_deferred_catalog_by_server_in_name_order() {
        let mut tm = ToolManager::new();
        tm.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__post"));
        tm.register_mcp_tool(
            "github".to_string(),
            StubTool::new("mcp__github__get_issue"),
        );
        tm.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__read"));
        tm.enable_all_registered();
        // The catalog is disclosure-mode material: with disclosure off every
        // MCP tool is a table member and nothing is deferred to publish.
        tm.set_disclosure(true);

        assert_eq!(
            tm.deferred_catalog_by_server(),
            vec![
                (
                    "github".to_string(),
                    vec!["mcp__github__get_issue".to_string()]
                ),
                (
                    "slack".to_string(),
                    vec![
                        "mcp__slack__post".to_string(),
                        "mcp__slack__read".to_string()
                    ]
                ),
            ]
        );
    }

    /// Given a resident server alongside a deferred one, disclosure on,
    /// When the table and the deferred catalog are computed,
    /// Then every tool of the resident server registers straight into the table
    /// (equivalent to loaded, not deferred) while the other server's tools stay
    /// in the catalog — and the catalog never lists a resident tool, because a
    /// resident tool is a table member, not a deferred one.
    #[test]
    fn should_admit_a_resident_servers_tools_into_the_table_when_disclosure_is_on() {
        let mut manager = manager_with_tools();
        manager.enable_all_registered();
        manager.set_disclosure(true);
        manager.set_resident_servers(vec!["github".to_string()]);

        let defs = manager.loop_tools();
        let names: Vec<&str> = defs.iter().map(|def| def.name.as_str()).collect();
        assert!(
            names.contains(&"mcp__github__get_issue"),
            "the resident server's tool is a table member: {names:?}"
        );
        assert!(
            !names.contains(&"mcp__slack__post"),
            "the non-resident server's tool stays deferred: {names:?}"
        );
        let resident = defs
            .iter()
            .find(|def| def.name == "mcp__github__get_issue")
            .expect("resident tool in table");
        assert!(
            !resident.deferred,
            "a resident tool ships its definition whole — the provider adapters drop deferred rows"
        );

        let catalog = manager.deferred_catalog_by_server();
        assert_eq!(
            catalog,
            vec![("slack".to_string(), vec!["mcp__slack__post".to_string()])],
            "the catalog lists only genuinely deferred tools"
        );
    }

    /// Given a resident server, disclosure on, and an explicit whitelist that
    /// does not admit the resident server's tool,
    /// When the table is computed,
    /// Then the resident tool stays out — residency relaxes the disclosure
    /// gate, never the whitelist ("filter first, disclose after").
    #[test]
    fn should_keep_a_resident_tool_out_when_the_whitelist_does_not_admit_it() {
        let mut manager = manager_with_tools();
        manager.set_active_tools(vec!["Read".to_string(), "mcp__slack__*".to_string()]);
        manager.set_disclosure(true);
        manager.set_resident_servers(vec!["github".to_string()]);

        let names = loop_names(&manager);
        assert!(!names.contains(&"mcp__github__get_issue".to_string()));
    }

    /// Given a resident server whose tools were already registered, disclosure
    /// on, When the resident list is cleared, Then residency is a live tier, not
    /// an irreversible stamp: the tools fall back to the deferred directory and
    /// leave the table.
    #[test]
    fn should_defer_a_resident_servers_tools_again_when_the_resident_list_is_cleared() {
        let mut manager = manager_with_tools();
        manager.enable_all_registered();
        manager.set_disclosure(true);
        manager.set_resident_servers(vec!["github".to_string()]);
        assert!(loop_names(&manager).contains(&"mcp__github__get_issue".to_string()));

        manager.set_resident_servers(Vec::new());

        assert!(!loop_names(&manager).contains(&"mcp__github__get_issue".to_string()));
        assert_eq!(
            manager.deferred_catalog_by_server(),
            vec![
                (
                    "github".to_string(),
                    vec!["mcp__github__get_issue".to_string()]
                ),
                ("slack".to_string(), vec!["mcp__slack__post".to_string()]),
            ]
        );
    }

    /// Given disclosure off, When a server is marked resident, Then the table is
    /// exactly the disclosure-off table — residency is a disclosure-mode tier and
    /// has nothing to add when every MCP tool is already visible.
    #[test]
    fn should_leave_the_table_unchanged_when_a_server_is_resident_and_disclosure_is_off() {
        let mut manager = manager_with_tools();
        manager.enable_all_registered();

        let before = loop_names(&manager);
        manager.set_resident_servers(vec!["github".to_string()]);

        assert_eq!(loop_names(&manager), before);
    }

    /// Given a loaded MCP tool and an unloaded one on the same server,
    /// When the deferred catalog is computed,
    /// Then only the unloaded tool is listed — a loaded tool already ships its
    /// full definition in the request's table, so re-announcing it would hand
    /// the model the same tool twice in two shapes.
    #[test]
    fn should_omit_loaded_tools_from_the_deferred_catalog() {
        let mut tm = ToolManager::new();
        tm.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__post"));
        tm.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__read"));
        tm.enable_all_registered();
        tm.set_disclosure(true);
        tm.load_mcp_tool("mcp__slack__read");

        assert_eq!(
            tm.deferred_catalog_by_server(),
            vec![("slack".to_string(), vec!["mcp__slack__post".to_string()])]
        );
    }

    /// Given an explicit whitelist naming one MCP tool by server glob,
    /// When the deferred catalog is computed,
    /// Then the catalog holds exactly the tools that glob admits — the
    /// catalog never names a tool `select_tools` would then refuse.
    #[test]
    fn should_filter_the_deferred_catalog_by_the_explicit_whitelist() {
        let mut tm = ToolManager::new();
        tm.register_mcp_tool("slack".to_string(), StubTool::new("mcp__slack__post"));
        tm.register_mcp_tool(
            "github".to_string(),
            StubTool::new("mcp__github__get_issue"),
        );
        tm.set_active_tools(vec!["mcp__slack__*".to_string()]);
        tm.set_disclosure(true);

        assert_eq!(
            tm.deferred_catalog_by_server(),
            vec![("slack".to_string(), vec!["mcp__slack__post".to_string()])]
        );
    }

    /// Given no MCP tools at all,
    /// When the deferred catalog is computed,
    /// Then it is empty — a session with no servers has no catalog to publish
    /// (builtins are never announcement material).
    #[test]
    fn should_return_an_empty_catalog_when_no_mcp_server_is_connected() {
        let mut tm = ToolManager::new();
        tm.register_builtin(StubTool::new("Echo"));
        tm.enable_all_registered();
        tm.set_disclosure(true);

        assert!(tm.deferred_catalog_by_server().is_empty());
    }
}
