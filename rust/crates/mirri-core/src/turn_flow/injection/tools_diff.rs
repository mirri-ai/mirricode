//! Tool-set announcements between turns.
//!
//! Two shapes carry the deferred catalog to the model, both folded back out
//! of the history the model can see:
//!
//! - the **catalog** — one `<tools_catalog>` block, one line per MCP server,
//!   describing that server's still-deferred tools (US6.2). A bucket that
//!   outgrows [`CATALOG_NAMES_PER_LINE`] keeps its single line but collapses
//!   the tail into an `… (N tools)` note, so the announcement is priced by
//!   servers instead of by tools;
//! - the **diff** — `<tools_added>` / `<tools_removed>` name lists, in the
//!   tag families ADR-3-R2 defined, for what a catalog line cannot express.
//!
//! The split keeps both bounded. A line is drawn once per server, so the
//! catalog costs O(servers) over a session rather than O(turns × servers).
//! The diff costs O(names that changed) on a server the model has been given
//! in full, so one arriving tool is one name. A server too large to enumerate
//! publishes its first [`CATALOG_NAMES_PER_LINE`] names and a count, and from
//! then on reports a move in that count — the one signal about it that keeps a
//! constant size.
//!
//! Folding is re-derived from history on every call rather than held in the
//! injector: the injector stays a pure function of (memory, snapshot), as
//! ADR-3-R2 requires, and a compaction that drops the announcements returns
//! the model to the catalog branch with no extra state to reset.
//!
//! The one thing history cannot carry is a resident tool: it is a table member
//! from registration and never announced, so the model holds it without any
//! record to fold. [`ResidentTierMemory`] is that record — a session-level set
//! of the resident names the model has been shown, which is what lets a
//! resident server's disappearance be named as removed.

use super::*;
use std::collections::HashMap;

// ====================================================================
// ToolsDiffInjector
// ====================================================================

/// How many tool names one catalog line lists before the remainder collapses
/// into an `… (N tools)` note (US6.2: a server with a hundred tools still
/// occupies one line — the catalog must not grow with the tool count).
///
/// Public to the crate so the announcement's tests can state their budgets
/// against the same cap the renderer uses rather than a copied literal.
pub(crate) const CATALOG_NAMES_PER_LINE: usize = 20;

/// The `select_tools` guidance appended to every announcement while
/// progressive disclosure is on (ADR-3: with disclosure off `select_tools`
/// is not configured, so an instruction pointing at it would be false).
pub(crate) const SELECT_TOOLS_GUIDANCE: &str = "Use the select_tools tool with exact names to load full tool definitions before calling them. Names listed as removed are no longer loadable — do not select them. Fold all announcements in this conversation in order to get the current list.";

/// Guidance while progressive disclosure and the MCP unified façade are both on
/// (SDR-015): the model discovers and invokes via namespace + local tool name.
pub(crate) const MCP_UNIFIED_FACADE_GUIDANCE: &str = "Use GetDynamicTools to list or inspect MCP tools (optionally pass `namespace`, `pattern`, or `toolName`). Invoke tools with CallDynamicTool using `namespace`, `toolName`, and `arguments` — do not call bare tool names or qualified mcp__ keys. Each catalog line's server label is the namespace; names on the line are local tool names for that server. Names listed as removed are no longer available. Fold all announcements in this conversation in order to get the current list.";

/// Between a catalog line's server label and its name list.
const CATALOG_LABEL_SEPARATOR: &str = ": ";
/// Before a truncated catalog line's tool count.
const TRUNCATION_NOTE_OPEN: &str = " … (";
/// After a truncated catalog line's tool count.
const TRUNCATION_NOTE_CLOSE: &str = " tools)";

/// What a published catalog line taught the model about its server.
#[derive(Clone, Copy)]
enum PublishedBucket {
    /// The line listed every deferred name on the server, so a name it does
    /// not carry is a genuinely new tool and gets named individually.
    Complete,
    /// The line stopped at [`CATALOG_NAMES_PER_LINE`] and published a count.
    /// The model knows the server holds more; it does not know which. A moved
    /// count redraws the line — the only per-turn signal about that server
    /// that keeps a constant size.
    Truncated { count: usize },
}

/// What the history's announcements have already told the model.
#[derive(Default)]
struct Announcements {
    /// Every name the model has been told is available — listed on a catalog
    /// line or named in `<tools_added>` — minus the ones since announced as
    /// removed. Seeded with the resident tier: a resident tool is a table
    /// member from registration and is never named in `<tools_added>`, so the
    /// tier seeds this set (both the live and the last-announced one) and a
    /// resident's disappearance is what turns into `<tools_removed>`.
    names: HashSet<String>,
    /// The servers a catalog line already described, and how far it went.
    servers: HashMap<String, PublishedBucket>,
}

impl Announcements {
    /// Fold one injected text block's tags into the announced state.
    fn fold(&mut self, text: &str) {
        for block in text.split("<tools_catalog>").skip(1) {
            let Some(end) = block.find("</tools_catalog>") else {
                continue;
            };
            for line in block[..end].lines() {
                // `<server>: <names>[ … (N tools)]`. The label boundary is the
                // **last** separator on the line, not the first: a server name
                // arrives verbatim from the user's `mcp.json` and may itself
                // contain `: ` (only tool names are sanitized — the MCP
                // qualifier restricts them to `[A-Za-z0-9_-]`, so they can
                // carry neither the separator, a comma, nor the truncation
                // note). Splitting on the first separator would read the label's
                // tail as a server of its own and its first fragment as a tool
                // name, so the very line this injector just wrote would fold
                // back into a phantom bucket and a phantom removal.
                let Some((server, listed)) = line.rsplit_once(CATALOG_LABEL_SEPARATOR) else {
                    continue;
                };
                let server = server.trim();
                if server.is_empty() {
                    continue;
                }
                let published = match parse_truncation_count(listed) {
                    Some(count) => PublishedBucket::Truncated { count },
                    None => PublishedBucket::Complete,
                };
                let listed = match listed.find(TRUNCATION_NOTE_OPEN) {
                    Some(note) => &listed[..note],
                    None => listed,
                };
                self.insert_names(listed);
                self.servers.insert(server.to_string(), published);
            }
        }
        for block in text.split("<tools_added>").skip(1) {
            if let Some(end) = block.find("</tools_added>") {
                self.insert_names(&block[..end]);
            }
        }
        for block in text.split("<tools_removed>").skip(1) {
            if let Some(end) = block.find("</tools_removed>") {
                for name in block[..end].split('\n').map(str::trim) {
                    if !name.is_empty() {
                        self.names.remove(name);
                    }
                }
            }
        }
    }

    /// Record names from a list. A catalog line separates them with commas, a
    /// diff block with newlines, so both are split here — safe because a tool
    /// name never contains a comma (the MCP qualifier sanitizes every name to
    /// `[A-Za-z0-9_-]`).
    fn insert_names(&mut self, listed: &str) {
        for name in listed.split([',', '\n']).map(str::trim) {
            if !name.is_empty() {
                self.names.insert(name.to_string());
            }
        }
    }
}

/// The tool count a truncated catalog line published, if it carried the note.
fn parse_truncation_count(listed: &str) -> Option<usize> {
    let (_, count) = listed.rsplit_once(TRUNCATION_NOTE_OPEN)?;
    count
        .strip_suffix(TRUNCATION_NOTE_CLOSE)?
        .trim()
        .parse()
        .ok()
}

/// The resident tier as the model has been told it — the session-level record
/// of which resident names were visible to the model at the last announcement.
///
/// History cannot carry this. A resident tool is a table member from
/// registration and is never announced, so it has no `<tools_added>` entry to
/// fold; when its server later goes away the current tier is simply empty, and
/// a history-only diff would see nothing to remove — the model would keep
/// believing a tool it can no longer call is available.
#[derive(Debug, Default)]
pub struct ResidentTierMemory {
    names: Mutex<HashSet<String>>,
}

impl ResidentTierMemory {
    /// Create an empty memory (a fresh session: nothing seen yet).
    pub fn new() -> Self {
        Self::default()
    }

    /// The resident names the model has been shown, as of the last
    /// announcement.
    pub fn announced(&self) -> HashSet<String> {
        self.names.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Record the residents visible right now.
    pub fn remember(&self, names: &[String]) {
        let mut seen = self.names.lock().unwrap_or_else(|e| e.into_inner());
        seen.clear();
        seen.extend(names.iter().cloned());
    }
}

/// Announce changes to the available tool set.
///
/// Folds what history has already announced (re-derives it each call) and
/// diffs it against the current snapshot. Both the snapshot and the catalog
/// are handed in by the assembly point — the injector itself holds no
/// policy, which is what makes it testable as a pure function.
pub struct ToolsDiffInjector {
    /// Every loadable dynamic (MCP) name, loaded or not — the removal scope.
    /// A loaded tool stays in it: loading moves the tool into the request's
    /// table, it does not remove it from the available set, so a load must
    /// never read as a removal.
    current_tools: Vec<String>,
    /// The deferred catalog, bucketed by MCP server: what a server the model
    /// has never been told about publishes.
    catalog: Vec<(String, Vec<String>)>,
    /// The resident tier's names — the tools that are table members from the
    /// start. They are neither loadable nor cataloged, so the diff would read
    /// their first sighting as an arrival; seeding them as announced is what
    /// keeps the first turn from naming them.
    resident: Vec<String>,
    /// The resident names the model already holds as visible — the previous
    /// announcement's tier, from [`ResidentTierMemory`]. A resident that is no
    /// longer in `resident` but still in here has gone away and is named as
    /// removed.
    remembered_resident: HashSet<String>,
    disclosure_enabled: bool,
    mcp_unified_facade: bool,
}

impl ToolsDiffInjector {
    /// Create a tools-diff injector from a snapshot of the loadable dynamic
    /// tools (typically `ToolManager::loadable_dynamic_tool_names()`), the
    /// per-server deferred catalog (typically
    /// `ToolManager::deferred_catalog_by_server()`), the resident tool names
    /// (typically `ToolManager::resident_tool_names()`), and whether
    /// progressive tool disclosure is active (typically
    /// `ToolManager::disclosure_enabled()`). When disclosure is disabled,
    /// `select_tools` is not configured, so the select_tools instruction tail
    /// is omitted from announcements (tool-calling ADR-3). Whitelist glob
    /// patterns (`mcp__*`, `mcp__<server>__*`) are dropped from the snapshot:
    /// they are activation directives, not callable tool names, and must not
    /// be announced to the LLM as tools.
    ///
    /// An empty `catalog` is meaningful: the snapshot then announces every
    /// name it grows as a `<tools_added>` list, which is the shape a caller
    /// with no server attribution can offer.
    ///
    /// `resident` is announced-into-the-past, never published: its tools are
    /// already in the request's table, and their servers are excluded from the
    /// catalog by `ToolManager::deferred_catalog_by_server`.
    ///
    /// `remembered_resident` is the tier the model was last told about (see
    /// [`ResidentTierMemory`]). The union of the two is what the model holds as
    /// visible, so a remembered resident that is no longer live is announced as
    /// removed rather than left as a stale claim.
    pub fn new(
        current_tools: Vec<String>,
        catalog: Vec<(String, Vec<String>)>,
        resident: Vec<String>,
        remembered_resident: HashSet<String>,
        disclosure_enabled: bool,
        mcp_unified_facade: bool,
    ) -> Self {
        Self {
            current_tools: current_tools
                .into_iter()
                .filter(|name| !name.ends_with('*'))
                .collect(),
            catalog,
            resident,
            remembered_resident,
            disclosure_enabled,
            mcp_unified_facade,
        }
    }
}

/// Render one server's catalog line: the server label, up to
/// [`CATALOG_NAMES_PER_LINE`] exact tool names, then — when the bucket is
/// larger — an `… (N tools)` note so the size stays visible while the bytes
/// do not follow it.
fn catalog_line(server: &str, names: &[String]) -> String {
    let listed = names.len().min(CATALOG_NAMES_PER_LINE);
    let mut line = format!(
        "{server}{CATALOG_LABEL_SEPARATOR}{}",
        names[..listed].join(", ")
    );
    if names.len() > listed {
        line.push_str(&format!(
            "{TRUNCATION_NOTE_OPEN}{}{TRUNCATION_NOTE_CLOSE}",
            names.len()
        ));
    }
    line
}

impl Injector for ToolsDiffInjector {
    fn inject(&self, memory: &ContextMemory) -> Option<String> {
        let history = memory.history();

        // Fold announced tools from history, starting from what the model
        // holds as visible regardless of any history entry: the resident tier
        // as last announced, plus the tier that is live now. Neither is ever
        // named in `<tools_added>`, so naming them here would be a false
        // arrival — while keeping them in the announced set is what makes a
        // later withdrawal a real `<tools_removed>` rather than silence.
        let mut announced = Announcements {
            names: self
                .remembered_resident
                .iter()
                .chain(self.resident.iter())
                .cloned()
                .collect(),
            ..Announcements::default()
        };
        for m in history.iter() {
            if m.origin == Some(PromptOrigin::SystemTrigger)
                || m.origin == Some(PromptOrigin::Injection)
            {
                let text = m.message.text_content();
                if text.contains("<tools_catalog>")
                    || text.contains("<tools_added>")
                    || text.contains("<tools_removed>")
                {
                    announced.fold(&text);
                }
            }
        }

        // Which server owns each deferred name. A name the catalog does not
        // bucket has no server attribution, so it can only be announced by
        // name — the shape a caller passing an empty catalog asks for.
        let bucket_of: HashMap<&str, &str> = self
            .catalog
            .iter()
            .flat_map(|(server, names)| names.iter().map(|name| (name.as_str(), server.as_str())))
            .collect();

        // Decide each bucket's fate, from the bucket's own names alone: the
        // catalog is the set of tools on offer, and a tool that leaves it by
        // being loaded is in the request's table already, not news.
        //
        // A server the model has never been told about gets its line: the
        // first turn for every connected server, and a later turn for a server
        // that arrived since. MCP connects settle in the background, so a cold
        // start routinely publishes its first server while the rest are still
        // coming up — without this the newcomers would each arrive as a
        // `<tools_added>` name list, which is the per-tool shape US6.2
        // replaces.
        //
        // A bucket already published in full names whatever it has gained: the
        // model holds its previous membership exactly, so the additions are a
        // diff of known sets. If it has also outgrown one line, the line is
        // redrawn truncated instead — the catalog never spends more than a line
        // on a server.
        //
        // A bucket published truncated reports its size as a count on the
        // same single line, and the line is redrawn whenever that count moves
        // — in either direction. Its line withheld the remainder, so the model
        // cannot tell a tool it was never shown from one that just arrived;
        // naming individual tools would mean naming the whole remainder, which
        // is the growth the truncation exists to prevent. Redrawing keeps the
        // one durable statement about that server truthful at the cost of a
        // line — a shrink is a real event too (a load, or a server that
        // reconnected with fewer tools), and leaving the old count in place
        // would make the catalog a stale claim about the tool surface.
        let mut new_buckets: Vec<(&str, &[String])> = Vec::new();
        // The servers whose withheld remainder a published line speaks for.
        let mut truncated_servers: HashSet<&str> = HashSet::new();
        // The names a line drawn this turn covers wholesale.
        let mut drawn: HashSet<&str> = HashSet::new();
        for (server, names) in &self.catalog {
            if names.is_empty() {
                continue;
            }
            let published = announced.servers.get(server);
            let draw = match published {
                None => true,
                Some(PublishedBucket::Complete) => names.len() > CATALOG_NAMES_PER_LINE,
                Some(PublishedBucket::Truncated { count }) => *count != names.len(),
            };
            if draw {
                new_buckets.push((server.as_str(), names.as_slice()));
                drawn.extend(names.iter().map(String::as_str));
            }
            if matches!(published, Some(PublishedBucket::Truncated { .. }))
                || names.len() > CATALOG_NAMES_PER_LINE
            {
                truncated_servers.insert(server.as_str());
            }
        }

        // Added: in the snapshot but announced by neither shape. A name on a
        // truncated bucket is excluded even when its own line did not change —
        // that line published a count instead of the name, so re-listing it
        // here would reintroduce the per-tool cost truncation removes.
        let added: Vec<&String> = self
            .current_tools
            .iter()
            .filter(|name| !announced.names.contains(*name))
            .filter(|name| !drawn.contains(name.as_str()))
            .filter(|name| {
                bucket_of
                    .get(name.as_str())
                    .is_none_or(|server| !truncated_servers.contains(server))
            })
            .collect();

        // Removed: announced by name but no longer available at all, sorted
        // alphabetically. The snapshot is the loadable dynamic scope, so a
        // tool that merely left the deferred catalog — by being loaded —
        // stays in it and never reads as removed.
        //
        let current_set: HashSet<&str> = self.current_tools.iter().map(String::as_str).collect();
        let mut removed: Vec<String> = announced
            .names
            .iter()
            .filter(|name| !current_set.contains(name.as_str()))
            .cloned()
            .collect();
        removed.sort();

        if added.is_empty() && removed.is_empty() && new_buckets.is_empty() {
            return None;
        }

        let mut blocks: Vec<String> = Vec::new();

        if !new_buckets.is_empty() {
            let mut block = String::from("<tools_catalog>\n");
            for (server, names) in &new_buckets {
                block.push_str(&catalog_line(server, names));
                block.push('\n');
            }
            block.push_str("</tools_catalog>");
            blocks.push(block);
        }

        if !added.is_empty() {
            let mut block = String::from("<tools_added>\n");
            for name in &added {
                block.push_str(name);
                block.push('\n');
            }
            block.push_str("</tools_added>");
            blocks.push(block);
        }

        if !removed.is_empty() {
            let mut block = String::from("<tools_removed>\n");
            for name in &removed {
                block.push_str(name);
                block.push('\n');
            }
            block.push_str("</tools_removed>");
            blocks.push(block);
        }

        let mut text = blocks.join("\n\n");
        if self.disclosure_enabled {
            text.push_str("\n\n");
            text.push_str(if self.mcp_unified_facade {
                MCP_UNIFIED_FACADE_GUIDANCE
            } else {
                SELECT_TOOLS_GUIDANCE
            });
        }

        Some(text)
    }
}
