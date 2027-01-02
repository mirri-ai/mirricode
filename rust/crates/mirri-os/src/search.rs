//! Content search via ripgrep.
//!
//! This module provides a [`ContentSearch`] trait and a [`RipgrepSearch`]
//! implementation that wraps the `rg` (ripgrep) subprocess. It mirrors the
//! TypeScript search integration: pattern matching, glob/type filtering,
//! sensitive-file filtering, output-size limits, and head-limit truncation.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use crate::path_access::PathAccess;
use crate::process::new_tokio_command;
use crate::search_domain::SearchDomainResolver;

/// Maximum stdout size we will read from ripgrep before killing the process.
///
/// 10 MiB — matches the TypeScript implementation's cap.
const MAX_OUTPUT_BYTES: usize = 10 * 1024 * 1024;

/// The hard-cap notice the tool layer renders when the search provider hit
/// `MAX_OUTPUT_BYTES` — exposed so both layers quote the same figure.
pub const MAX_OUTPUT_BYTES_NOTICE: &str = "10485760";

/// Timeout for the ripgrep subprocess.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(20);

/// VCS metadata directories always excluded from search results (TS
/// `VCS_DIRECTORIES_TO_EXCLUDE`), regardless of `include_ignored`.
const VCS_DIRECTORIES_TO_EXCLUDE: &[&str] = &[".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

/// Column cap applied to non-content modes (`--max-columns`), matching TS
/// `RG_MAX_COLUMNS`, so a single pathological line cannot blow up the output
/// budget. Content mode omits it — the actual match text must surface verbatim.
const RG_MAX_COLUMNS: u32 = 500;

/// Parameters that control a content search invocation.
///
/// Mirrors the TypeScript `SearchParams` interface.
#[derive(Debug, Clone)]
pub struct SearchParams {
    /// Regex pattern to search for.
    pub pattern: String,
    /// Root paths to search in. Multiple roots are searched in a single rg
    /// invocation; for `content` output the result groups are ordered by
    /// their position in this array (stable group ordering — rg's own
    /// multi-path output order is nondeterministic).
    ///
    /// The default is a single empty path (`vec![PathBuf::new()]`), matching
    /// the legacy `PathBuf::new()` semantics — rg itself reports the error.
    pub paths: Vec<PathBuf>,
    /// Optional regular expression excluding matching lines from results.
    ///
    /// Applied as a post-parse filter: matches whose line text matches this
    /// pattern are dropped (content mode also drops their orphan context
    /// lines, and files/count modes drop files whose matches are all
    /// excluded).
    pub exclude_line_pattern: Option<String>,
    /// Optional glob filter (e.g. `"*.ts"`). Only files matching this glob are
    /// searched. A pattern containing a path separator (e.g. `"src/**/*.ts"`)
    /// is matched against each file's path relative to the search root.
    pub glob: Option<String>,
    /// Optional file type filter (e.g. `"ts"`, `"rust"`). Maps to `rg --type`.
    pub file_type: Option<String>,
    /// Case-insensitive search.
    pub case_insensitive: bool,
    /// Multiline mode (allows patterns to span line boundaries).
    pub multiline: bool,
    /// Output mode: `"content"`, `"files"`, or `"count"`.
    pub output_mode: String,
    /// Number of context lines before each match.
    pub context_before: u32,
    /// Number of context lines after each match.
    pub context_after: u32,
    /// Combined context lines (sets both before and after). Takes precedence
    /// over `context_before` and `context_after` when non-zero.
    pub context: u32,
    /// Maximum number of results to return. `usize::MAX` means unlimited.
    pub head_limit: usize,
    /// Number of leading matches to skip before collecting results. Used
    /// together with `head_limit` to page through large result sets.
    pub offset: usize,
    /// Whether to include line numbers in content-mode output. Defaults to
    /// `true`. Meta-information only: the parser always keeps the real line
    /// number in parsed matches; whether it is *displayed* is the tool
    /// layer's decision.
    pub line_numbers: bool,
    /// Include files excluded by `.gitignore`.
    pub include_ignored: bool,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            paths: vec![PathBuf::new()],
            exclude_line_pattern: None,
            glob: None,
            file_type: None,
            case_insensitive: false,
            multiline: false,
            output_mode: "content".to_string(),
            context_before: 0,
            context_after: 0,
            context: 0,
            head_limit: usize::MAX,
            offset: 0,
            line_numbers: true,
            include_ignored: false,
        }
    }
}

/// A single search match.
///
/// In `content` mode all fields are populated. In `files` mode
/// only `path` is meaningful (`line_number` is 0, `line` is empty). In
/// `count` mode `line_number` carries the per-file match count.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchMatch {
    /// Path of the file that matched.
    pub path: String,
    /// 1-based line number of the match. In `count` mode this holds the
    /// total match count for the file.
    #[serde(rename = "lineNumber")]
    pub line_number: u64,
    /// The text of the matching line.
    pub line: String,
    /// 0-based column offset of the match within the line.
    pub column: u64,
    /// `true` for actual pattern matches, `false` for context lines emitted
    /// by `-A`/`-B`/`-C`. In `files`/`count` modes this is always `true`.
    ///
    /// Pagination (`offset`/`head_limit`) and `total_matches` count only
    /// entries with `is_match == true`; whether the line number is *shown*
    /// stays a tool-layer concern.
    #[serde(default)]
    pub is_match: bool,
}

/// The result of a content search.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SearchResult {
    /// Collected matches, capped at `head_limit`.
    pub matches: Vec<SearchMatch>,
    /// Total number of matches found (may exceed `matches.len()` if truncated).
    #[serde(rename = "totalMatches")]
    pub total_matches: usize,
    /// `true` if the result set was truncated due to `head_limit` or the output
    /// size cap.
    pub truncated: bool,
    /// `true` if the underlying rg output was cut off at the hard stdout cap
    /// (10 MiB) rather than by `head_limit` pagination. Distinguishes the
    /// two so the tool layer can render the hard-cap notice.
    #[serde(default)]
    pub truncated_by_size: bool,
    /// Number of matches dropped by `exclude_line_pattern`. Counts actual
    /// matches only — context lines trimmed alongside an excluded match and
    /// sensitive-file drops are not included. When `truncated_by_size` is
    /// `true` the count reflects only the (partial) stream that was read.
    #[serde(default)]
    pub excluded_matches: usize,
    /// Ignored directories that no search domain covers, relative to the
    /// search root that resolved them (requirement N2.1) — the union over
    /// [`SearchParams::paths`], deduplicated in first-seen order.
    ///
    /// The empty-result note's raw material: a search that finds nothing while
    /// having skipped part of its own scope says so, and each path listed here
    /// can be searched by naming it explicitly. Directories only — a file is
    /// never a directory-level skip (N2.3). Empty when
    /// [`SearchParams::include_ignored`] is set (every ignore source is off, so
    /// no directory is skipped), when no root resolves a skipped directory, and
    /// on payloads that predate the field.
    #[serde(default)]
    pub skipped_ignored_paths: Vec<String>,
}

/// Async content search abstraction.
///
/// All methods are async via RPITIT (return-position impl trait in trait), so
/// no `async-trait` macro is required. Implementors must be `Send + Sync`.
#[allow(async_fn_in_trait)]
pub trait ContentSearch: Send + Sync {
    /// Search for `params.pattern` under `params.path` and return matches.
    async fn search(&self, params: &SearchParams) -> anyhow::Result<SearchResult>;
}

/// [`ContentSearch`] implementation backed by the `rg` (ripgrep) subprocess.
///
/// The resolver is held as a field so its per-root memo survives across
/// searches (architecture ADR-3): discovery is paid once per process, not once
/// per grep.
#[derive(Debug, Default)]
pub struct RipgrepSearch {
    /// Resolves a search root into its disjoint search domains.
    resolver: SearchDomainResolver,
}

impl RipgrepSearch {
    /// Create a new `RipgrepSearch`.
    pub fn new() -> Self {
        Self::default()
    }
}

impl ContentSearch for RipgrepSearch {
    async fn search(&self, params: &SearchParams) -> anyhow::Result<SearchResult> {
        search_with_ripgrep(params, &self.resolver).await
    }
}

/// Expand the caller's search roots with the nested-repository domains each one
/// resolves into (architecture §2.3, ADR-4).
///
/// Each domain root is appended to the caller's roots as an extra `rg` argv
/// path, so a single subprocess covers the primary domain under its own ignore
/// chain and every nested repository under its own — the argv-path semantics
/// ripgrep already has, rather than a second mechanism that would have to
/// reproduce them. The caller's roots stay first and verbatim, which is what
/// makes a search that resolves no domain produce exactly the legacy argv
/// (requirement V4).
///
/// Three filters keep the argv honest:
///
/// - `include_ignored` short-circuits the expansion. With every ignore source
///   off the primary root already reaches everything below it, so adding the
///   domains would report their files twice.
/// - A domain covered by another domain is dropped. rg emits a record per argv
///   path that reaches a file, so an inner repository reachable through an
///   outer domain would otherwise be reported twice (ADR-6's disjoint union).
/// - A domain that no longer exists is dropped. The resolver memo lives as long
///   as the process (ADR-3), so a repository removed after discovery is still
///   in the memo — and rg fails the whole search on a missing path.
fn effective_search_roots(resolver: &SearchDomainResolver, params: &SearchParams) -> Vec<PathBuf> {
    let roots = params.paths.clone();
    if params.include_ignored {
        return roots;
    }

    let mut domains: Vec<PathBuf> = Vec::new();
    for root in &params.paths {
        // The default params carry a single empty path — the legacy "rg's own
        // cwd" shape, which names no directory whose domains could be resolved
        // — and a file root has nothing below it.
        if root.as_os_str().is_empty() || !root.is_dir() {
            continue;
        }
        for relative in resolver.resolve(root).nested_repo_roots {
            let domain = root.join(relative);
            if domain.is_dir() {
                domains.push(domain);
            }
        }
    }

    // Keep only the maximal domains; a covered one is reachable through the
    // domain covering it.
    let domains: Vec<PathBuf> = domains
        .iter()
        .filter(|domain| {
            !domains
                .iter()
                .any(|other| other != *domain && domain.starts_with(other))
        })
        .cloned()
        .collect();
    let domains: Vec<PathBuf> = domains
        .into_iter()
        .filter(|domain| !roots.contains(domain))
        .collect();

    let mut roots = roots;
    roots.extend(domains);
    roots
}

/// The ignored directories the search leaves unsearched, over every caller
/// root (requirement N2.1).
///
/// This is the empty-result note's raw material rather than part of the argv:
/// it reports the blind spots of the search, while [`effective_search_roots`]
/// decides where rg is pointed. The resolver memo (ADR-3) makes the second
/// `resolve` per root free — the walk behind it already ran for the argv.
///
/// A root naming no directory (the legacy empty path, or a file) resolves no
/// domain, mirroring the argv expansion. `include_ignored` short-circuits the
/// same way: with every ignore source off nothing is skipped. A drill-down that
/// exhausted its budget needs no separate signal — the directories it never
/// probed are already reported as skipped, which is what the note speaks to.
fn unsearched_ignored_paths(resolver: &SearchDomainResolver, params: &SearchParams) -> Vec<String> {
    if params.include_ignored {
        return Vec::new();
    }

    let mut skipped: Vec<String> = Vec::new();
    for root in &params.paths {
        if root.as_os_str().is_empty() || !root.is_dir() {
            continue;
        }
        for relative in resolver.resolve(root).skipped_ignored_paths {
            let path = relative.to_string_lossy().into_owned();
            if !skipped.contains(&path) {
                skipped.push(path);
            }
        }
    }
    skipped
}

/// Build the `rg` argument list from [`SearchParams`].
///
/// The first element of the returned tuple is the args for the `rg` invocation
/// (excluding the program name). The second element is the resolved output
/// mode string (lowercased). The pattern and search path are appended by the
/// caller ([`search_with_ripgrep`]) because they must come last.
fn build_args(params: &SearchParams) -> (Vec<String>, String) {
    let mode = params.output_mode.to_lowercase();
    let mut args: Vec<String> = Vec::new();

    match mode.as_str() {
        "files" => {
            args.push("--files-with-matches".to_string());
        }
        "count" => {
            args.push("--count-matches".to_string());
        }
        _ => {
            // content mode — emit JSON for structured parsing.
            args.push("--json".to_string());
        }
    }

    // Hidden files are always searched (TS parity: `--hidden` is turned on
    // unconditionally); `include_ignored` only adds `--no-ignore` so gitignored
    // files (node_modules, build outputs) are also matched.
    args.push("--hidden".to_string());
    if params.include_ignored {
        args.push("--no-ignore".to_string());
    }

    // VCS metadata directories (.git and similar) are always skipped, even
    // when include_ignored is set (spec .gitignore and similar).
    for dir in VCS_DIRECTORIES_TO_EXCLUDE {
        args.push("--glob".to_string());
        args.push(format!("!{dir}"));
    }

    // Non-content modes cap the column width so a single huge line (minified
    // files, giant JSON) cannot monopolize the output budget. Content mode
    // leaves it off — the match text must surface verbatim (rerun the rg
    // parser against unchanged data).
    if mode != "content" {
        args.push("--max-columns".to_string());
        args.push(RG_MAX_COLUMNS.to_string());
    }

    if params.case_insensitive {
        args.push("-i".to_string());
    }
    if params.multiline {
        args.push("-U".to_string());
        args.push("--multiline-dotall".to_string());
    }
    if let Some(ft) = &params.file_type {
        args.push("--type".to_string());
        args.push(ft.clone());
    }
    if let Some(glob) = &params.glob {
        args.push("--glob".to_string());
        args.push(glob.clone());
    }
    // `-C` takes precedence over `-A` and `-B` — when set, only pass `-C`.
    if params.context > 0 {
        args.push("-C".to_string());
        args.push(params.context.to_string());
    } else {
        if params.context_before > 0 {
            args.push("-B".to_string());
            args.push(params.context_before.to_string());
        }
        if params.context_after > 0 {
            args.push("-A".to_string());
            args.push(params.context_after.to_string());
        }
    }

    (args, mode)
}

/// Resolve the `rg` executable to invoke.
///
/// Resolution order (read-only — nothing is ever downloaded or spawned):
/// 1. Any `rg` executable on `PATH` → the plain name `"rg"` (the spawn then
///    behaves exactly as before, including the "ripgrep not found in PATH"
///    error when it is absent).
/// 2. Otherwise `<MIRRICODE_HOME || $HOME/.mirri-code>/bin/rg` — the binary
///    cached by the desktop/CLI installers — when it exists and is
///    executable; its absolute path is returned.
/// 3. Otherwise `"rg"`, preserving the historical spawn-failure error text.
fn resolve_rg_path() -> PathBuf {
    if which_exists_on_path("rg") {
        return PathBuf::from("rg");
    }
    if let Some(cached) = cached_rg_path()
        && is_executable_file(&cached)
    {
        return cached;
    }
    PathBuf::from("rg")
}

/// Look for an executable file named `name` on `PATH` without spawning it.
/// On Windows both `name` and `name.exe` are probed (WO-2).
fn which_exists_on_path(name: &str) -> bool {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).collect())
        .unwrap_or_default();
    which_exists_on_path_with(
        &path_dirs,
        name,
        &|candidate: &Path| is_executable_file(candidate),
        cfg!(windows),
    )
}

/// The parameterized PATH probe behind [`which_exists_on_path`]: scan the
/// given directories for `name`, additionally probing `name.exe` when
/// `windows` is set (WO-2 — a PATHEXT-unaware plain join misses the
/// installer-cached `rg.exe`). Pure over the injected directory list and
/// hit predicate so the probe is testable on any host.
fn which_exists_on_path_with(
    path_dirs: &[PathBuf],
    name: &str,
    is_hit: &dyn Fn(&Path) -> bool,
    windows: bool,
) -> bool {
    let suffixes: [&str; 2] = if windows { ["", ".exe"] } else { ["", ""] };
    for dir in path_dirs {
        for suffix in suffixes {
            if is_hit(&dir.join(format!("{name}{suffix}"))) {
                return true;
            }
        }
    }
    false
}

/// The cached-rg candidate under the Mirri home directory (this crate's
/// single home seam — see [`crate::home`]). On Windows the `.exe` suffix is
/// appended (WO-2).
fn cached_rg_path() -> Option<PathBuf> {
    cached_rg_path_with(crate::home::mirri_home_dir, cfg!(windows))
}

/// The parameterized cached-rg candidate behind [`cached_rg_path`]: derive
/// the `<home>/bin/rg` (`.exe`-suffixed on Windows) path from the injected
/// home resolver so the shape is testable on any host. The `windows` flag
/// (not `cfg!`) drives the suffix — the point of the parameterization is
/// verifying the Windows shape on any host.
fn cached_rg_path_with(home: fn() -> Option<PathBuf>, windows: bool) -> Option<PathBuf> {
    let suffix = if windows { ".exe" } else { "" };
    home().map(|home| home.join("bin").join(format!("rg{suffix}")))
}

/// Whether `path` is an existing file we may execute.
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        // On non-Unix platforms the execute bit does not exist; a present
        // regular file is the best available signal.
        true
    }
}

/// Run ripgrep and collect its output, enforcing the output-size cap.
///
/// Returns `(stdout_bytes, truncated_by_size)`. If the output exceeds
/// [`MAX_OUTPUT_BYTES`] the child is killed and `truncated_by_size` is `true`.
/// `rg_cwd` optionally pins the subprocess working directory (see
/// [`rg_invocation`]).
async fn run_ripgrep(
    args: &[String],
    rg_cwd: Option<&std::path::Path>,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut cmd = new_tokio_command(&resolve_rg_path().to_string_lossy());
    cmd.args(args);
    if let Some(dir) = rg_cwd {
        cmd.current_dir(dir);
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .context("failed to spawn rg — ripgrep not found in PATH")?;

    let mut stdout = child.stdout.take().context("rg stdout was not piped")?;
    let mut stderr = child.stderr.take().context("rg stderr was not piped")?;

    // Read stdout with a size cap. We read in chunks so we can detect the cap
    // before slurping the entire pipe buffer.
    let mut out: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated_by_size = false;

    loop {
        let n = tokio::select! {
            biased;
            read_result = stdout.read(&mut buf) => {
                match read_result {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => return Err(anyhow::Error::new(e).context("failed to read rg stdout")),
                }
            }
        };

        if out.len() + n > MAX_OUTPUT_BYTES {
            // Only keep up to the cap.
            let remaining = MAX_OUTPUT_BYTES.saturating_sub(out.len());
            out.extend_from_slice(&buf[..remaining]);
            truncated_by_size = true;
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }

    if truncated_by_size {
        // Best-effort kill.
        let _ = child.start_kill();
        let _ = child.wait().await;
    } else {
        // Wait for the process to finish, with a timeout.
        //
        // We use `wait()` (which borrows `&mut self`) rather than
        // `wait_with_output()` (which takes `self` by value) because we have
        // already consumed stdout/stderr via the pipes, and we need `child` to
        // remain available for `start_kill()` in the timeout branch.
        match tokio::time::timeout(SEARCH_TIMEOUT, child.wait()).await {
            Ok(Ok(_status)) => {
                // stdout already consumed via the pipe; nothing else to do.
            }
            Ok(Err(e)) => {
                return Err(e).context("failed to wait for rg");
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                anyhow::bail!(
                    "ripgrep search timed out after {} seconds",
                    SEARCH_TIMEOUT.as_secs()
                );
            }
        }
    }

    // Surface stderr if ripgrep exited non-zero and we have no stdout. We read
    // stderr opportunistically (non-blocking) — if it is empty we just proceed.
    let mut stderr_str = String::new();
    let _ = tokio::time::timeout(
        Duration::from_millis(100),
        stderr.read_to_string(&mut stderr_str),
    )
    .await;

    // ripgrep exits with code 1 when there are no matches — that is not an
    // error for us. Only surface real failures (code 2+ or non-UTF8 stderr
    // mentioning error). When truncated by size we don't treat the kill as an
    // error.
    if !truncated_by_size && out.is_empty() && stderr_str.contains("error") {
        anyhow::bail!("ripgrep failed: {stderr_str}");
    }

    Ok((out, truncated_by_size))
}

/// Deserialize helper for a single `--json` line from ripgrep.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum RgJsonLine {
    Match {
        data: MatchData,
    },
    /// Context line emitted when `-A`, `-B`, or `-C` is active.
    /// Has the same shape as `Match` but no `submatches`.
    Context {
        data: MatchData,
    },
    /// Everything else ripgrep emits on `--json` (`begin` / `end` /
    /// `summary` stream markers and any future type) — parsed and dropped,
    /// since only `Match` and `Context` lines carry results.
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
struct MatchData {
    path: RgPath,
    #[serde(default)]
    line_number: Option<u64>,
    lines: RgLines,
    #[serde(default)]
    submatches: Vec<Submatch>,
}

#[derive(Debug, Deserialize)]
struct RgPath {
    text: String,
}

#[derive(Debug, Deserialize)]
struct RgLines {
    text: String,
}

#[derive(Debug, Deserialize)]
struct Submatch {
    start: u64,
}

/// Compute the rg search paths, subprocess cwd, and resolve roots for a
/// search.
///
/// `roots` are the search roots of the invocation — the caller's paths plus
/// whatever [`effective_search_roots`] appended for their nested repositories
/// (architecture §2.3).
///
/// When a glob filter is active, ripgrep matches a `--glob` pattern
/// containing a `/` against paths relative to its own cwd — with absolute
/// search paths such a pattern is matched against absolute paths and
/// silently matches nothing. So whenever a `/`-bearing glob is combined with
/// one or more search roots, rg runs with its cwd pinned to the common
/// ancestor of the roots, receives the roots as cwd-relative paths, and the
/// result layer resolves the emitted `./relative` records back against each
/// root (mirrors the TS Grep/Glob tools' F11 fix). Without such a glob
/// nothing depends on rg's cwd, so the legacy invocation — absolute paths,
/// no cwd pinning — is kept.
///
/// A domain set takes the pinned shape too: several argv paths need a stable
/// relative form, and their common ancestor is the search root that resolved
/// them. Without a domain set the condition is the caller's own multi-path
/// case, so a search over one root keeps the byte-identical legacy argv
/// (requirement V4).
///
/// Multi-path searches validate every root up front: a missing root is
/// named explicitly in a `search path does not exist: ...` error (rg's own
/// message for a missing path among several is generic; naming the element
/// is a US-G2 requirement).
///
/// Returns `(rg_search_paths, rg_cwd, resolve_roots)`. `rg_cwd` is `Some`
/// only for the common-ancestor case; `resolve_roots` is non-empty only
/// then, and carries the original (absolute) roots for record resolution.
fn rg_invocation(
    roots: &[PathBuf],
    glob: Option<&str>,
) -> anyhow::Result<(Vec<String>, Option<PathBuf>, Vec<PathBuf>)> {
    let glob_has_separator =
        glob.is_some_and(|g| g.contains(std::path::MAIN_SEPARATOR) || g.contains('/'));
    let pin_common_ancestor = glob_has_separator || roots.len() > 1;

    if !pin_common_ancestor {
        // Legacy shape: absolute paths on argv, no cwd pinning, no resolve
        // roots. A single-file root cannot serve as a cwd, so it stays
        // absolute even with a `/`-bearing glob (its records then carry
        // absolute paths and need no resolution).
        //
        // A missing single root is reported by rg itself; the spawn does
        // not fail on a nonexistent cwd.
        return Ok((
            roots
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            None,
            Vec::new(),
        ));
    }

    // Validate every root before spawning — name the missing element.
    for path in roots {
        if !path.try_exists().unwrap_or(false) {
            anyhow::bail!("search path does not exist: {}", path.display());
        }
    }

    let ancestor = common_ancestor(roots);
    let mut search_paths = Vec::with_capacity(roots.len());
    for path in roots {
        // The ancestor is computed as a path-component prefix, so
        // stripping always succeeds for well-formed inputs; a degenerate
        // empty ancestor degrades to the absolute form (rg still resolves
        // it, only glob matching loses root relativity).
        let arg = path
            .strip_prefix(&ancestor)
            .map(|rel| rel.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
        // A root that IS the common ancestor strips to the empty path — rg
        // rejects an empty-string argv element with exit 2 (`IO error for
        // operation on :`). `.` keeps the invocation cwd-relative (cwd is
        // pinned to the ancestor) and glob matching intact.
        let arg = if arg.is_empty() { ".".to_string() } else { arg };
        search_paths.push(arg);
    }

    Ok((search_paths, Some(ancestor), roots.to_vec()))
}

/// Compute the common ancestor directory of `paths`.
///
/// The ancestor is the longest shared leading-component prefix of the input
/// paths; it never resolves symlinks (a cwd must match the form the roots
/// were given in, so `./relative` records resolve back lexically). Degenerate
/// inputs (empty slice) map to the current directory. A single-file root
/// contributes its parent directory — rg needs a directory as its cwd.
fn common_ancestor(paths: &[PathBuf]) -> PathBuf {
    let mut iter = paths.iter();
    let Some(first) = iter.next() else {
        return PathBuf::from(".");
    };
    let mut ancestor: Vec<std::ffi::OsString> = if first.is_dir() {
        first
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect()
    } else {
        first
            .parent()
            .map(|parent| {
                parent
                    .components()
                    .map(|c| c.as_os_str().to_os_string())
                    .collect()
            })
            .unwrap_or_default()
    };

    for path in iter {
        // The first mismatching component truncates the ancestor; equal
        // prefixes keep it. A root that is a file can only contribute its
        // parent — which is always at least as short.
        let components: Vec<std::ffi::OsString> = path
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect();
        let components = if path.is_dir() {
            components
        } else {
            let mut trimmed = components;
            trimmed.pop();
            trimmed
        };
        let mut new_len = 0;
        for (a, b) in ancestor.iter().zip(components.iter()) {
            if a != b {
                break;
            }
            new_len += 1;
        }
        ancestor.truncate(new_len);
    }

    // A single-file root with no parent (e.g. `/a.rs`) degenerates to the
    // filesystem root — still a usable cwd; a truly empty ancestor falls
    // back to the current directory so the spawn never fails on `""`.
    let mut result = PathBuf::new();
    for component in &ancestor {
        result.push(component);
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

/// Parse `--files-with-matches` output (files × exclude: a file survives
/// only when at least one of its matches escapes the exclude pattern).
fn parse_files_with_matches_excluded(
    entries: Vec<SearchMatch>,
    head_limit: usize,
    offset: usize,
) -> (Vec<SearchMatch>, usize, bool) {
    // Context entries (possible when -A/-B/-C accompanied the forced --json
    // invocation) never keep a file alive on their own.
    let entries: Vec<SearchMatch> = entries.into_iter().filter(|m| m.is_match).collect();
    let mut files: Vec<SearchMatch> = Vec::new();
    for entry in &entries {
        if !files.iter().any(|m| m.path == entry.path) {
            files.push(entry.clone());
        }
    }
    let total_matches = files.len();
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut truncated = false;
    for (i, file) in files.into_iter().enumerate() {
        if i < offset {
            continue;
        }
        if matches.len() < head_limit {
            matches.push(SearchMatch {
                line_number: 0,
                line: String::new(),
                column: 0,
                is_match: true,
                path: file.path,
            });
        } else {
            truncated = true;
        }
    }
    (matches, total_matches, truncated)
}

/// Parse a `--json` stream into count-mode form (count × exclude: only
/// matches escaping the exclude pattern are counted, per file).
fn parse_count_matches_excluded(
    entries: Vec<SearchMatch>,
    head_limit: usize,
    offset: usize,
) -> (Vec<SearchMatch>, usize, bool) {
    // Only actual matches count (see parse_files_with_matches_excluded).
    let entries: Vec<SearchMatch> = entries.into_iter().filter(|m| m.is_match).collect();
    // Per-file kept match counts, in first-seen file order.
    let mut counts: Vec<(String, u64)> = Vec::new();
    for entry in entries {
        if let Some((_, count)) = counts.iter_mut().find(|(p, _)| *p == entry.path) {
            *count += 1;
        } else {
            counts.push((entry.path, 1));
        }
    }
    let total_matches = counts.len();
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut truncated = false;
    for (i, (path, count)) in counts.into_iter().enumerate() {
        if i < offset {
            continue;
        }
        if matches.len() < head_limit {
            matches.push(SearchMatch {
                path,
                line_number: count,
                line: String::new(),
                column: 0,
                is_match: true,
            });
        } else {
            truncated = true;
        }
    }
    (matches, total_matches, truncated)
}

/// Run the full search pipeline: spawn rg, parse output, filter sensitive
/// files, apply head_limit.
async fn search_with_ripgrep(
    params: &SearchParams,
    resolver: &SearchDomainResolver,
) -> anyhow::Result<SearchResult> {
    let roots = effective_search_roots(resolver, params);
    let skipped_ignored_paths = unsearched_ignored_paths(resolver, params);
    let (rg_search_paths, rg_cwd, _resolve_roots) = rg_invocation(&roots, params.glob.as_deref())?;
    let search_roots = roots;

    // files/count × exclude_line_pattern cannot be answered by rg's own
    // --files-with-matches/--count-matches (they know nothing of the exclude
    // filter) — force the --json path and merge per-file afterwards.
    let exclude_forced_json =
        params.output_mode.to_lowercase() != "content" && params.exclude_line_pattern.is_some();
    let (mut args, mode) = build_args(params);
    if exclude_forced_json {
        // build_args already pushed the mode flag first; strip it so the
        // invocation becomes a plain content-mode --json search.
        match mode.as_str() {
            "files" => {
                args.retain(|a| a != "--files-with-matches");
            }
            "count" => {
                args.retain(|a| a != "--count-matches");
            }
            _ => {}
        }
        args.insert(0, "--json".to_string());
    }

    // The pattern and search paths always come last.
    args.push(params.pattern.clone());
    for path in &rg_search_paths {
        args.push(path.clone());
    }

    let (output, truncated_by_size) = run_ripgrep(&args, rg_cwd.as_deref()).await?;

    // One PathAccess per search root: every record is judged by the root it
    // belongs to (longest-prefix match), so sensitive-file detection stays
    // correct across disjoint roots. Nested domains need no entry of their own:
    // a domain path starts with the root that resolved it, and for a sensitive
    // file the owning root and the domain disagree only on the leading
    // workspace prefix, which is not a sensitive component.
    let roots = RootContext {
        roots: params.paths.clone(),
        cwd: rg_cwd,
        accesses: params
            .paths
            .iter()
            .map(|root| PathAccess::new(root.clone()))
            .collect(),
    };

    let (mut matches, total_matches, truncated, excluded_matches) = if exclude_forced_json {
        // Collect full JSON matches, apply the exclude filter, then merge
        // into the requested files/count shape.
        let exclude_line_pattern = params.exclude_line_pattern.as_deref();
        let (entries, _total, _trunc, excluded_matches) =
            collect_json_entries(&output, &roots, exclude_line_pattern)?;
        let (matches, total_matches, truncated) = match mode.as_str() {
            "files" => parse_files_with_matches_excluded(entries, params.head_limit, params.offset),
            _ => parse_count_matches_excluded(entries, params.head_limit, params.offset),
        };
        (matches, total_matches, truncated, excluded_matches)
    } else {
        let excluded_matches = 0usize;
        match mode.as_str() {
            "files" => {
                let (m, t, tr) = parse_files_with_matches(
                    &output,
                    &roots,
                    params.head_limit,
                    params.offset,
                    params.exclude_line_pattern.as_deref(),
                )?;
                (m, t, tr, excluded_matches)
            }
            "count" => {
                let (m, t, tr) =
                    parse_count_matches(&output, &roots, params.head_limit, params.offset)?;
                (m, t, tr, excluded_matches)
            }
            _ => {
                let (m, t, tr, e) = parse_json_content(
                    &output,
                    &roots,
                    params.head_limit,
                    params.offset,
                    params.exclude_line_pattern.as_deref(),
                    ContextWindow::from_params(params),
                )?;
                (m, t, tr, e)
            }
        }
    };

    if mode == "content" && search_roots.len() > 1 {
        // Stable group ordering: rg's multi-path output order is
        // nondeterministic, so content matches are re-ordered by their
        // owning root's position in the search roots (longest-prefix match).
        // `sort_by_key` is stable, so within a group rg's original order
        // (file order, line order) is preserved. This makes offset/head_limit
        // pagination reproducible across runs.
        //
        // The roots are the expanded ones: a single caller path whose nested
        // repositories made the invocation multi-path is ordered the same
        // way, with the domains following their caller root.
        matches.sort_by_key(|m| {
            group_index(std::path::Path::new(&m.path), &search_roots).unwrap_or(usize::MAX)
        });
    }

    Ok(SearchResult {
        matches,
        total_matches,
        truncated: truncated || truncated_by_size,
        truncated_by_size,
        excluded_matches,
        skipped_ignored_paths,
    })
}

/// Per-root context shared by the output parsers.
///
/// Records emitted by rg mirror the argv form: absolute when absolute paths
/// were passed, cwd-relative (possibly `./`-prefixed) when the cwd was
/// pinned to the common ancestor. `resolve` maps every record back to its
/// original absolute form; sensitivity is then judged by the record's
/// owning root (longest-prefix match), falling back to the first root for
/// records that escape all roots (e.g. paths pulled in by a glob).
struct RootContext {
    /// The original search roots, in `params.paths` order.
    roots: Vec<PathBuf>,
    /// The rg subprocess cwd, pinned when argv paths were made relative.
    cwd: Option<PathBuf>,
    /// One access per search root, parallel to `roots`.
    accesses: Vec<PathAccess>,
}

impl RootContext {
    /// Resolve a raw record path from rg output into its absolute form.
    ///
    /// The joined result is lexically normalized (`.` and redundant
    /// separators collapsed, no symlink resolution) so `./relative` records
    /// resolve to the same textual form as the original root — the tempdir
    /// symlink on macOS must not be canonicalized away.
    fn resolve(&self, raw: &str) -> String {
        let path = Path::new(raw);
        if path.is_absolute() {
            return raw.to_string();
        }
        match &self.cwd {
            Some(cwd) => lexical_clean(&cwd.join(path))
                .to_string_lossy()
                .into_owned(),
            // No pinned cwd means the argv paths were absolute and rg
            // echoes them back as-is; keep the raw text so nothing is lost.
            None => raw.to_string(),
        }
    }

    /// Judge a resolved absolute record path for sensitivity using the
    /// owning root's access instance (longest-prefix match).
    fn is_sensitive(&self, absolute: &Path) -> bool {
        let access = match group_index(absolute, &self.roots) {
            Some(index) => &self.accesses[index],
            None => &self.accesses[0],
        };
        access.is_sensitive(absolute)
    }
}

/// Lexically clean a path: drop `.` components and collapse redundant
/// separators without resolving symlinks (the cwd and roots are given in
/// the same textual form, so records resolve back to that form).
fn lexical_clean(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                // `..` cannot escape: cwd-joined records are root-relative.
                // Popping keeps the path honest without touching the fs.
                cleaned.pop();
            }
            _ => cleaned.push(component.as_os_str()),
        }
    }
    if cleaned.as_os_str().is_empty() {
        cleaned.push(".");
    }
    cleaned
}

/// Index of the search root that owns `path` — the root sharing the longest
/// leading-component prefix with it. `None` when no root is a prefix (the
/// match sorts last, after all root groups).
fn group_index(path: &Path, roots: &[PathBuf]) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None; // (matched components, index)
    for (index, root) in roots.iter().enumerate() {
        let mut root_components = root.components().peekable();
        if root_components.peek().is_none() {
            continue;
        }
        let mut path_components = path.components();
        let mut matched = 0usize;
        for root_component in root_components.by_ref() {
            match path_components.next() {
                Some(path_component) if root_component == path_component => matched += 1,
                _ => break,
            }
        }
        // Only whole-component prefixes count (`/foo/bar` does not own
        // `/foo/baz`): every root component must have been consumed.
        if root_components.peek().is_none()
            && matched > 0
            && best.is_none_or(|(len, _)| matched > len)
        {
            best = Some((matched, index));
        }
    }
    best.map(|(_, index)| index)
}

/// Collect all match entries from a `--json` stream, resolving paths,
/// applying sensitive-file filtering, and dropping excluded matches.
///
/// Shared by the content pipeline and the files/count × exclude merge paths.
/// Returns the kept entries, the number of matches dropped by the exclude
/// pattern (single counting point — the downstream merge functions only see
/// the already-filtered entries), and a placeholder total/truncation pair
/// (always `0`/`false`; pagination happens downstream).
fn collect_json_entries(
    output: &[u8],
    roots: &RootContext,
    exclude_line_pattern: Option<&str>,
) -> anyhow::Result<(Vec<SearchMatch>, usize, bool, usize)> {
    let exclude = exclude_line_pattern
        .map(regex::Regex::new)
        .transpose()
        .map_err(|e| {
            let pattern = exclude_line_pattern.unwrap_or_default();
            anyhow::anyhow!("Grep failed: invalid exclude_line_pattern '{pattern}': {e}")
        })?;
    let text = String::from_utf8_lossy(output);
    let mut entries: Vec<SearchMatch> = Vec::new();
    let mut excluded_matches = 0usize;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed: RgJsonLine = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let (data, is_match) = match parsed {
            RgJsonLine::Match { data } => (data, true),
            RgJsonLine::Context { data } => (data, false),
            _ => continue,
        };
        let absolute = roots.resolve(&data.path.text);
        if roots.is_sensitive(Path::new(&absolute)) {
            continue;
        }
        if let (Some(exclude), true) = (&exclude, is_match)
            && exclude.is_match(data.lines.text.trim_end_matches('\n'))
        {
            // Single counting point for excluded hits: context lines trimmed
            // downstream and sensitive-file drops above are not counted.
            excluded_matches += 1;
            continue;
        }
        let column = if is_match {
            data.submatches.first().map(|s| s.start).unwrap_or(0)
        } else {
            0
        };
        entries.push(SearchMatch {
            path: absolute,
            line_number: data.line_number.unwrap_or(0),
            line: data.lines.text.trim_end_matches('\n').to_string(),
            column,
            is_match,
        });
    }
    Ok((entries, 0, false, excluded_matches))
}

/// The effective context window for a search, mirroring `build_args`:
/// `-C` takes precedence over `-A`/`-B` when non-zero.
#[derive(Debug, Clone, Copy)]
struct ContextWindow {
    before: u32,
    after: u32,
}

impl ContextWindow {
    /// Derive the effective window from raw search params.
    fn from_params(params: &SearchParams) -> Self {
        if params.context > 0 {
            Self {
                before: params.context,
                after: params.context,
            }
        } else {
            Self {
                before: params.context_before,
                after: params.context_after,
            }
        }
    }
}

/// Parse `--json` output (content mode).
///
/// Post-parse pipeline (Task 2 design): **collect everything first, then
/// filter, then paginate** —
///
/// 1. Collect all match and context entries in output order, each keeping
///    its real line number and an `is_match` flag.
/// 2. Apply the exclude pattern (if any) to actual matches only.
/// 3. Window-trim orphan context: for each *kept* match, recompute the
///    context window `[line - C, line + C]` (with `-B`/`-A` asymmetry when
///    those were used instead of `-C`); a context line survives only if it
///    falls inside some kept match's window. Context belonging to excluded
///    matches is dropped. Note that `-B` context is emitted *before* its
///    match, so ownership cannot be assigned during collection — hence the
///    post-hoc window recomputation.
/// 4. Paginate by match count: `offset` skips the first `offset` matches,
///    `head_limit` caps how many matches are collected; context lines ride
///    along with the matches that are actually collected. `total_matches`
///    counts kept matches across the whole set.
///
/// `line_numbers` is meta-information only — the parser never zeroes line
/// numbers; display is the tool layer's concern.
fn parse_json_content(
    output: &[u8],
    roots: &RootContext,
    head_limit: usize,
    offset: usize,
    exclude_line_pattern: Option<&str>,
    window: ContextWindow,
) -> anyhow::Result<(Vec<SearchMatch>, usize, bool, usize)> {
    // Step 1 + 2: full collection with exclude filtering.
    let (mut entries, _, _, excluded_matches) =
        collect_json_entries(output, roots, exclude_line_pattern)?;

    // Step 3: window-trim orphan context. A context line survives only when
    // it falls inside some kept match's window (windows are per-file: line
    // numbers alone are not unique across files).
    if entries.iter().any(|m| !m.is_match) {
        let windows: Vec<(String, u64, u64)> = entries
            .iter()
            .filter(|m| m.is_match)
            .map(|m| {
                let line = m.line_number;
                (
                    m.path.clone(),
                    line.saturating_sub(u64::from(window.before)),
                    line.saturating_add(u64::from(window.after)),
                )
            })
            .collect();
        entries.retain(|m| {
            m.is_match
                || windows.iter().any(|(path, lo, hi)| {
                    m.path == *path && m.line_number >= *lo && m.line_number <= *hi
                })
        });
    }

    // Step 4: paginate by match count.
    let total_matches = entries.iter().filter(|m| m.is_match).count();
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut seen_matches = 0usize;
    let mut truncated = false;

    for entry in entries {
        if entry.is_match {
            if seen_matches < offset {
                seen_matches += 1;
                continue;
            }
            if matches.iter().filter(|m| m.is_match).count() >= head_limit {
                truncated = true;
                break;
            }
            seen_matches += 1;
            matches.push(entry);
        } else {
            // Context lines ride along on the page; they were already
            // window-validated, so keeping them preserves continuity.
            matches.push(entry);
        }
    }

    Ok((matches, total_matches, truncated, excluded_matches))
}

/// Parse `--files-with-matches` output.
///
/// Each line is a file path. `offset` skips the first N entries before
/// collecting. `exclude_line_pattern` is accepted only so an invalid pattern is
/// reported with the same error shape as the other modes — exclude-bearing
/// files searches are routed through the `--json` path by the caller and
/// never reach this parser with a filter to apply.
fn parse_files_with_matches(
    output: &[u8],
    roots: &RootContext,
    head_limit: usize,
    offset: usize,
    exclude_line_pattern: Option<&str>,
) -> anyhow::Result<(Vec<SearchMatch>, usize, bool)> {
    if let Some(pattern) = exclude_line_pattern
        .map(regex::Regex::new)
        .transpose()
        .map_err(|e| {
            anyhow::anyhow!(
                "Grep failed: invalid exclude_line_pattern '{pattern}': {e}",
                pattern = exclude_line_pattern.unwrap_or_default()
            )
        })?
    {
        // Unreachable in practice (see doc comment); treated as "no filter"
        // so the plain files listing still answers.
        drop(pattern);
    }
    let text = String::from_utf8_lossy(output);
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut total_matches: usize = 0;
    let mut truncated = false;

    for line in text.lines() {
        let path = line.trim();
        if path.is_empty() {
            continue;
        }

        let absolute = roots.resolve(path);
        if roots.is_sensitive(Path::new(&absolute)) {
            continue;
        }

        total_matches += 1;

        // Skip entries within the offset range.
        if total_matches <= offset {
            continue;
        }

        if matches.len() < head_limit {
            matches.push(SearchMatch {
                path: absolute,
                line_number: 0,
                line: String::new(),
                column: 0,
                is_match: true,
            });
        } else {
            truncated = true;
        }
    }

    Ok((matches, total_matches, truncated))
}

/// Parse `--count-matches` output.
///
/// Each line is `path:count`. `offset` skips the first N entries before
/// collecting.
fn parse_count_matches(
    output: &[u8],
    roots: &RootContext,
    head_limit: usize,
    offset: usize,
) -> anyhow::Result<(Vec<SearchMatch>, usize, bool)> {
    let text = String::from_utf8_lossy(output);
    let mut matches: Vec<SearchMatch> = Vec::new();
    let mut total_matches: usize = 0;
    let mut truncated = false;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Split on the last colon — paths may contain colons on Windows, but
        // ripgrep uses `:` as the separator. The count is always the final
        // segment.
        let (path, count_str) = match line.rsplit_once(':') {
            Some((p, c)) => (p, c),
            None => continue,
        };

        let count: u64 = match count_str.trim().parse() {
            Ok(v) => v,
            Err(_) => continue,
        };

        let absolute = roots.resolve(path);
        if roots.is_sensitive(Path::new(&absolute)) {
            continue;
        }

        total_matches += 1;

        // Skip entries within the offset range.
        if total_matches <= offset {
            continue;
        }

        if matches.len() < head_limit {
            matches.push(SearchMatch {
                path: absolute,
                line_number: count,
                line: String::new(),
                column: 0,
                is_match: true,
            });
        } else {
            truncated = true;
        }
    }

    Ok((matches, total_matches, truncated))
}

/// Object-safe (dyn-compatible) mirror of [`ContentSearch`].
///
/// The RPITIT trait cannot be used as `dyn ContentSearch`, so provider
/// injection goes through this erased twin: the one method returns a boxed
/// `Send` future instead. [`RipgrepSearch`] implements both; test doubles
/// implement only this trait.
pub trait DynContentSearch: Send + Sync {
    /// Search for `params.pattern` under `params.path` and return matches.
    fn search<'a>(&'a self, params: &'a SearchParams) -> DynSearchFuture<'a>;
}

/// The boxed future returned by [`DynContentSearch::search`].
pub type DynSearchFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<SearchResult>> + Send + 'a>>;

/// [`DynContentSearch`] implementation delegating to [`RipgrepSearch`]'s
/// [`ContentSearch`] method (the RPITIT future is `Send`, so it boxes
/// directly).
impl DynContentSearch for RipgrepSearch {
    fn search<'a>(&'a self, params: &'a SearchParams) -> DynSearchFuture<'a> {
        Box::pin(<Self as ContentSearch>::search(self, params))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use super::*;

    // Tests that mutate the process-global `PATH` / `MIRRICODE_HOME` hold
    // the workspace-wide async env guard for their whole body: the guard
    // must span the `.await` on the rg spawn — releasing early would let
    // another test rewrite `PATH` mid-spawn (16-test-execution-strategy.md
    // §4.2 rule 8) — and every write goes through the guard's `set`, which
    // restores the previous values when the guard drops.

    /// Write a fixture file under `dir`.
    fn write_file(dir: &Path, name: &str, content: &str) {
        std::fs::write(dir.join(name), content).unwrap();
    }

    /// A portable fake `rg` that emits the JSON stream one real match would:
    /// a `begin` line, a `match` line for `<search-dir>/hello.txt`, and an
    /// `end` line. The search directory is the last CLI argument.
    const FAKE_RG_SCRIPT: &str = r#"#!/bin/sh
# Fake rg: emit one JSON match for <search-dir>/hello.txt.
for last; do :; done
printf '{"type":"begin","data":{"path":{"text":"%s/hello.txt"}}}\n' "$last"
printf '{"type":"match","data":{"path":{"text":"%s/hello.txt"},"lines":{"text":"needle line"},"line_number":1,"submatches":[{"start":0,"end":6}]}}\n' "$last"
printf '{"type":"end","data":{"path":{"text":"%s/hello.txt"}}}\n' "$last"
exit 0
"#;

    /// A fake `rg` for glob-filtered searches: reports the subprocess cwd
    /// (via `pwd -P`, because `$PWD` is inherited from the parent
    /// environment rather than reflecting the child's cwd) as the matched
    /// line text, and emits a `./relative` record path the way a real rg
    /// does when invoked with `.` as the search path.
    const FAKE_RG_CWD_SCRIPT: &str = r#"#!/bin/sh
# Fake rg: report the child cwd and emit one ./relative JSON match.
CWD=$(pwd -P)
printf '{"type":"begin","data":{"path":{"text":"./hello.txt"}}}\n'
printf '{"type":"match","data":{"path":{"text":"./hello.txt"},"lines":{"text":"%s"},"line_number":1,"submatches":[{"start":0,"end":6}]}}\n' "$CWD"
printf '{"type":"end","data":{"path":{"text":"./hello.txt"}}}\n'
exit 0
"#;

    /// Install a fake `rg` with the given script into `<dir>/bin` and return
    /// the bin directory.
    fn install_custom_rg(dir: &Path, script: &str) -> std::path::PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let rg = bin.join("rg");
        std::fs::write(&rg, script).unwrap();
        let mut perms = std::fs::metadata(&rg).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&rg, perms).unwrap();
        bin
    }

    /// Install the default fake `rg` (single absolute-path match) into
    /// `<dir>/bin` and return the bin directory.
    fn install_fake_rg(dir: &Path) -> std::path::PathBuf {
        install_custom_rg(dir, FAKE_RG_SCRIPT)
    }

    /// Prepend `bin` to `PATH` on the held env guard (the guard restores
    /// the original `PATH` when it drops).
    fn prepend_to_path(env: &mut mirri_test_support::env::AsyncEnvGuard, bin: &Path) {
        let mut dirs = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .collect::<Vec<_>>();
        dirs.insert(0, bin.to_path_buf());
        env.set("PATH", std::env::join_paths(dirs).expect("join PATH"));
    }

    #[tokio::test]
    async fn should_return_error_naming_ripgrep_when_rg_is_missing_from_path() {
        // Given a PATH that cannot contain any `rg` binary
        let mut env = mirri_test_support::env::async_lock().await;
        let empty_bin = tempfile::tempdir().unwrap();
        env.set("PATH", empty_bin.path());
        // And no cached rg under the fallback home (a machine-level
        // ~/.mirri-code/bin/rg must not rescue this test's missing-binary
        // expectation)
        let empty_home = tempfile::tempdir().unwrap();
        env.set("MIRRICODE_HOME", empty_home.path());

        // And a searchable directory with a matching line
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "hello.txt", "needle line\n");
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![dir.path().to_path_buf()],
            ..Default::default()
        };

        // When a content search runs
        let err = match ContentSearch::search(&RipgrepSearch::new(), &params).await {
            Ok(_) => panic!("search should fail when rg is unavailable"),
            Err(err) => err,
        };

        // Then the error explains that ripgrep could not be spawned rather
        // than panicking
        assert!(
            err.to_string().contains("ripgrep not found"),
            "error was: {err}"
        );
    }

    #[tokio::test]
    async fn should_use_the_cached_rg_binary_when_path_misses_and_cache_exists() {
        // Given a fake rg installed under the MIRRICODE_HOME bin cache
        let mut env = mirri_test_support::env::async_lock().await;
        let home = tempfile::tempdir().unwrap();
        install_fake_rg(home.path());
        env.set("MIRRICODE_HOME", home.path());
        // And a PATH that cannot contain any `rg` binary
        let empty_bin = tempfile::tempdir().unwrap();
        env.set("PATH", empty_bin.path());

        // And a file with a matching line under the search root
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "hello.txt", "needle line\n");
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![dir.path().to_path_buf()],
            ..Default::default()
        };

        // When a content search runs
        let result = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds via the cached rg");

        // Then the cached rg's match is parsed into a SearchMatch
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].line, "needle line");
        assert_eq!(result.matches[0].line_number, 1);
    }

    #[tokio::test]
    async fn should_return_parsed_matches_when_rg_is_available_on_path() {
        // Given a fake rg that emits one JSON match, placed first on PATH
        let mut env = mirri_test_support::env::async_lock().await;
        let tmp = tempfile::tempdir().unwrap();
        prepend_to_path(&mut env, &install_fake_rg(tmp.path()));

        // And a file with a matching line under the search root
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "hello.txt", "needle line\n");
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![dir.path().to_path_buf()],
            ..Default::default()
        };

        // When a content search runs
        let result = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then the fake rg's match is parsed into a SearchMatch
        assert_eq!(result.matches.len(), 1);
        assert_eq!(result.matches[0].line, "needle line");
        assert_eq!(result.matches[0].line_number, 1);
        assert_eq!(result.matches[0].column, 0);
        assert!(
            result.matches[0].path.ends_with("hello.txt"),
            "path was: {}",
            result.matches[0].path
        );
        assert_eq!(result.total_matches, 1);
        assert!(!result.truncated);
    }

    #[tokio::test]
    async fn should_run_rg_from_the_search_root_when_a_glob_filter_is_active() {
        // Given a fake rg that reports its own cwd and emits a ./relative
        // record path, placed first on PATH
        let mut env = mirri_test_support::env::async_lock().await;
        let tmp = tempfile::tempdir().unwrap();
        prepend_to_path(&mut env, &install_custom_rg(tmp.path(), FAKE_RG_CWD_SCRIPT));

        // And a search whose root differs from the process cwd, with a glob
        // filter active
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "hello.txt", "needle line\n");
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![dir.path().to_path_buf()],
            glob: Some("src/**/*.rs".to_string()),
            ..Default::default()
        };

        // When the search runs
        let result = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then rg ran with its cwd pinned to the search root (the fake rg
        // echoes `pwd -P` as the matched line, and `current_dir` resolves
        // through the same symlinked tempdir path)
        let expected_cwd = dir.path().canonicalize().expect("canonicalize search root");
        assert_eq!(result.matches.len(), 1, "one match expected");
        assert_eq!(result.matches[0].line, expected_cwd.to_string_lossy());

        // And the ./relative record path was resolved back to the original
        // (non-canonical) absolute search-root form
        assert_eq!(
            result.matches[0].path,
            dir.path().join("hello.txt").to_string_lossy(),
            "record path should be resolved against the search root"
        );
    }

    #[tokio::test]
    async fn should_keep_the_legacy_invocation_when_no_glob_filter_is_active() {
        // Given a fake rg that emits an absolute-path match keyed on the
        // search directory passed as its last CLI argument
        let mut env = mirri_test_support::env::async_lock().await;
        let tmp = tempfile::tempdir().unwrap();
        prepend_to_path(&mut env, &install_fake_rg(tmp.path()));

        // And a search without a glob filter
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "hello.txt", "needle line\n");
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![dir.path().to_path_buf()],
            ..Default::default()
        };

        // When the search runs
        let result = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then rg received the absolute search root (the fake rg echoes it
        // back as the record path) — no cwd pinning, no `.` search path
        assert!(
            result.matches[0].path.ends_with("hello.txt"),
            "path was: {}",
            result.matches[0].path
        );
    }

    #[tokio::test]
    async fn should_drop_excluded_matches_and_orphan_context_lines() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a file with matches on lines 2(skip)/3(keep)/8(keep) searched
        // with -C 2, producing windows over lines 1-5 and 6-10
        let tmp = tempfile::tempdir().unwrap();
        let body = "noise\nnoise\nskip\nkeep\nnoise\nnoise\nnoise\nkeep\nnoise\nnoise\n";
        std::fs::write(tmp.path().join("a.txt"), body).unwrap();
        let params = SearchParams {
            pattern: "skip|keep".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "content".to_string(),
            context: 2,
            exclude_line_pattern: Some("skip".to_string()),
            ..Default::default()
        };

        // When the search runs with an exclude pattern dropping the skip line
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then excluded matches do not count toward the total
        assert_eq!(r.total_matches, 2, "skip line excluded from total");
        assert!(
            r.matches.iter().all(|m| !m.line.contains("skip")),
            "{:?}",
            r.matches
        );
        // And keep@8's before-context (lines 6-7) survives while skip@2's
        // window line 1 is an orphan and is dropped
        let lines: Vec<u64> = r.matches.iter().map(|m| m.line_number).collect();
        assert!(
            lines.contains(&6) && lines.contains(&7),
            "-B context must survive: {lines:?}"
        );
        assert!(
            !lines.contains(&1),
            "skip's orphan context must be dropped: {lines:?}"
        );
    }

    #[tokio::test]
    async fn should_count_limit_and_total_by_matches_not_context_lines() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a file with 20 alternating hit/noise line pairs — 20 matches
        // each with 1 after-context line
        let tmp = tempfile::tempdir().unwrap();
        let body: String = (0..20).flat_map(|_| ["hit\n", "noise\n"]).collect();
        std::fs::write(tmp.path().join("a.txt"), &body).unwrap();
        let params = SearchParams {
            pattern: "hit".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "content".to_string(),
            head_limit: 3,
            context_after: 1,
            ..Default::default()
        };

        // When the search runs with head_limit 3
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then the budget counts only actual matches, not context lines, and
        // total_matches counts matches across the whole result set
        assert_eq!(
            r.matches.iter().filter(|m| m.is_match).count(),
            3,
            "budget by match count"
        );
        assert_eq!(r.total_matches, 20, "total counts matches only");
    }

    #[tokio::test]
    async fn should_keep_real_line_numbers_when_line_numbers_is_false() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a file whose only match is on line 2, searched with
        // line_numbers=false
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "noise\nneedle\n").unwrap();
        let params = SearchParams {
            pattern: "needle".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            line_numbers: false,
            ..Default::default()
        };

        // When the search runs
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then the parsed match keeps the real line number — whether to
        // display it is the tool layer's decision, not the parser's
        assert_eq!(r.matches[0].line_number, 2);
    }

    #[tokio::test]
    async fn should_apply_exclude_line_pattern_in_files_mode() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given two files where a.txt's only match is excluded and b.txt has
        // a kept match
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "skip\n").unwrap();
        std::fs::write(tmp.path().join("b.txt"), "keep\n").unwrap();
        let params = SearchParams {
            pattern: "skip|keep".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "files".to_string(),
            exclude_line_pattern: Some("skip".to_string()),
            ..Default::default()
        };

        // When the files-mode search runs with an exclude pattern
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then a file whose matches are all excluded disappears entirely
        let paths: Vec<&str> = r.matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![tmp.path().join("b.txt").to_str().unwrap()],
            "a.txt with all matches excluded must vanish: {paths:?}"
        );
    }

    #[tokio::test]
    async fn should_report_how_many_matches_the_exclude_line_pattern_dropped() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a file with 3 matches, one of which the exclude pattern drops
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "keep\nskip\nkeep\n").unwrap();
        let params = SearchParams {
            pattern: "keep|skip".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "content".to_string(),
            exclude_line_pattern: Some("skip".to_string()),
            ..Default::default()
        };

        // When the search runs with an exclude pattern
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then the dropped match count is reported alongside the kept total
        assert_eq!(r.total_matches, 2, "kept matches only");
        assert_eq!(r.excluded_matches, 1, "excluded hits are counted");
    }

    #[tokio::test]
    async fn should_report_zero_excluded_matches_when_no_exclude_line_pattern_is_set() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a plain search with no exclude pattern
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "keep\nkeep\n").unwrap();
        let params = SearchParams {
            pattern: "keep".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "content".to_string(),
            ..Default::default()
        };

        // When the search runs
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then nothing was excluded
        assert_eq!(r.total_matches, 2);
        assert_eq!(r.excluded_matches, 0, "no exclude pattern, no drops");
    }

    #[tokio::test]
    async fn should_report_excluded_matches_when_files_mode_drops_a_whole_file() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given two files with hits, where a.txt's hits are ALL excluded
        // (session-61a0ff40 shape: files × exclude forces the --json merge)
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "skip\nskip\n").unwrap();
        std::fs::write(tmp.path().join("b.txt"), "keep\n").unwrap();
        let params = SearchParams {
            pattern: "skip|keep".to_string(),
            paths: vec![tmp.path().to_path_buf()],
            output_mode: "files".to_string(),
            exclude_line_pattern: Some("skip".to_string()),
            ..Default::default()
        };

        // When the files-mode search runs with an exclude pattern
        let r = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then a.txt vanishes and every one of its dropped hits is counted
        let paths: Vec<&str> = r.matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![tmp.path().join("b.txt").to_str().unwrap()],
            "a.txt with all matches excluded must vanish: {paths:?}"
        );
        assert_eq!(r.excluded_matches, 2, "both of a.txt's hits were dropped");
    }

    // -------------------------------------------------------------------------
    // Nested-repository search domains (architecture §2.3, ADR-4)
    // -------------------------------------------------------------------------

    /// Build a workspace that is itself a repository.
    ///
    /// The `.git` directory is the only signal discovery and the ignore chain
    /// need — no git binary is ever invoked. A real `rg` is required (CI
    /// installs ripgrep), matching the other end-to-end tests in this module.
    fn repo_workspace(gitignore: &str) -> tempfile::TempDir {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join(".git")).expect("main .git");
        write_file(workspace.path(), ".gitignore", gitignore);
        workspace
    }

    /// Mark the directory at `dir` as a repository root.
    fn mark_repo(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).expect("nested .git");
    }

    /// The content-search params for `pattern` under `root`.
    fn search_params(root: &Path, pattern: &str) -> SearchParams {
        SearchParams {
            pattern: pattern.to_string(),
            paths: vec![root.to_path_buf()],
            ..Default::default()
        }
    }

    /// The matched paths of a search result, in result order.
    fn matched_paths(result: &SearchResult) -> Vec<String> {
        result.matches.iter().map(|m| m.path.clone()).collect()
    }

    #[tokio::test]
    async fn should_find_matches_inside_nested_repos_from_workspace_root() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given an aggregate workspace whose ignore chain hides `agg/`, with an
        // independent repository inside it holding the only match
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        mark_repo(&root.join("agg/product-a"));
        write_file(
            &root.join("agg/product-a"),
            "README.md",
            "the needle lives inside a product repo\n",
        );
        write_file(root, "notes.txt", "nothing relevant here\n");

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then the nested repository's file is found even though the workspace
        // ignore chain prunes `agg/` on the primary walk
        assert_eq!(
            matched_paths(&result),
            vec![root.join("agg/product-a/README.md").to_string_lossy()],
            "the nested repository is a search domain of the workspace root"
        );
    }

    #[tokio::test]
    async fn should_apply_nested_repos_own_ignore_chain_for_grep() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a workspace that ignores `agg/` and every `*.log`, holding a
        // repository whose own chain ignores `node_modules/`
        let workspace = repo_workspace("/agg/\n*.log\n");
        let root = workspace.path();
        let repo = root.join("agg/product-a");
        mark_repo(&repo);
        write_file(&repo, ".gitignore", "/node_modules/\n");
        write_file(&repo, "debug.log", "needle in the log\n");
        std::fs::create_dir_all(repo.join("node_modules")).unwrap();
        write_file(
            &repo.join("node_modules"),
            "pkg.js",
            "needle in the package\n",
        );

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then the repository's own chain governs its subtree: the parent's
        // `*.log` rule does not cross the `.git` boundary, while the
        // repository's own `node_modules/` rule still filters
        assert_eq!(
            matched_paths(&result),
            vec![repo.join("debug.log").to_string_lossy()],
            "the nested repo's ignore chain applies inside its own domain"
        );
    }

    #[tokio::test]
    async fn should_keep_single_repo_workspace_unchanged() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a single-repository workspace that ignores `target/`
        let workspace = repo_workspace("/target/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        write_file(
            &root.join("target"),
            "x.txt",
            "needle in the build output\n",
        );
        std::fs::create_dir_all(root.join("src")).unwrap();
        write_file(&root.join("src"), "a.txt", "needle in the source\n");

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then only the tracked file matches — an ignored directory holding no
        // repository keeps the historical pruning (requirement V4)
        assert_eq!(
            matched_paths(&result),
            vec![root.join("src/a.txt").to_string_lossy()],
            "a workspace without nested repositories behaves exactly as before"
        );
    }

    #[tokio::test]
    async fn should_report_each_match_once_when_nested_repo_domains_overlap() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a repository holding a nested repository of its own, both under
        // the ignored `agg/` directory
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let outer = root.join("agg/product-a");
        mark_repo(&outer);
        write_file(&outer, "README.md", "needle in the outer repo\n");
        mark_repo(&outer.join("sub"));
        write_file(&outer.join("sub"), "x.txt", "needle in the inner repo\n");

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then each file is reported once. rg emits a record per argv path that
        // reaches a file, so passing both domains would double-report the inner
        // repository (ADR-6 keeps the domain set a disjoint union).
        let mut paths = matched_paths(&result);
        paths.sort();
        let mut expected = vec![
            outer.join("README.md").to_string_lossy().into_owned(),
            outer.join("sub/x.txt").to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(
            paths, expected,
            "overlapping domains must not double-report"
        );
        assert_eq!(result.total_matches, 2, "the inner file is counted once");
    }

    #[tokio::test]
    async fn should_not_expand_domains_when_ignored_files_are_included() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given the aggregate layout and a search that includes ignored files
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let repo = root.join("agg/product-a");
        mark_repo(&repo);
        write_file(&repo, "README.md", "needle in the readme\n");
        write_file(&repo, "debug.log", "needle in the log\n");

        // When the search runs with include_ignored
        let params = SearchParams {
            include_ignored: true,
            ..search_params(root, "needle")
        };
        let result = ContentSearch::search(&RipgrepSearch::new(), &params)
            .await
            .expect("search succeeds");

        // Then each file is reported exactly once: with every ignore source
        // off, the primary root already reaches the nested repository, so
        // expanding domains would duplicate every record
        let mut paths = matched_paths(&result);
        paths.sort();
        let mut expected = vec![
            repo.join("README.md").to_string_lossy().into_owned(),
            repo.join("debug.log").to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(paths, expected, "include_ignored must not expand domains");
    }

    #[tokio::test]
    async fn should_not_disclose_sensitive_files_inside_a_nested_repo_domain() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a nested repository that holds both a secret and an ordinary
        // file carrying the pattern
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let repo = root.join("agg/product-a");
        mark_repo(&repo);
        write_file(&repo, ".env", "needle=secret\n");
        write_file(&repo, "README.md", "needle in the readme\n");

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then the secret is filtered out of the new domain exactly as it is
        // from the primary one, and neither the matches nor the total disclose
        // that it exists (requirement N1.4 / V3)
        assert_eq!(
            matched_paths(&result),
            vec![repo.join("README.md").to_string_lossy()],
            "a sensitive file inside a nested repository stays filtered"
        );
        assert_eq!(result.total_matches, 1, "the secret is not counted either");
    }

    #[tokio::test]
    async fn should_order_nested_domain_matches_after_the_root_group_for_stable_paging() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a workspace with its own match plus two nested repositories,
        // each holding one
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let product_a = root.join("agg/product-a");
        let product_b = root.join("agg/product-b");
        mark_repo(&product_a);
        mark_repo(&product_b);
        write_file(root, "a.txt", "needle in the root\n");
        write_file(&product_a, "README.md", "needle in product a\n");
        write_file(&product_b, "README.md", "needle in product b\n");

        // When the workspace root is searched
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(root, "needle"))
            .await
            .expect("search succeeds");

        // Then the result is grouped by search root in argv order — the caller
        // root first, then the domains — so `offset`/`head_limit` page over a
        // stable order instead of whatever order rg's parallel walk finished in
        assert_eq!(
            matched_paths(&result),
            vec![
                root.join("a.txt").to_string_lossy().into_owned(),
                product_a.join("README.md").to_string_lossy().into_owned(),
                product_b.join("README.md").to_string_lossy().into_owned(),
            ],
            "domain groups follow the caller root, in argv order"
        );
    }

    #[tokio::test]
    async fn should_search_an_explicitly_named_nested_repo_under_an_ignored_dir() {
        let _lock = mirri_test_support::env::async_lock().await;
        // Given a workspace whose ignore chain hides `agg/`, holding a nested
        // repository with a file of its own plus a `*.log` file the workspace's
        // non-anchored rule would exclude outside the repository
        let workspace = repo_workspace("/agg/\n*.log\n");
        let root = workspace.path();
        let repo = root.join("agg/product-a");
        mark_repo(&repo);
        write_file(&repo, "README.md", "needle in the readme\n");
        write_file(&repo, "debug.log", "needle in the log\n");

        // When the nested repository is named explicitly as the search path
        let result = ContentSearch::search(&RipgrepSearch::new(), &search_params(&repo, "needle"))
            .await
            .expect("search succeeds");

        // Then its files are found — an explicit argv path is not blocked by
        // the parent's directory-level ignore (V2) — including the `*.log` file,
        // because the workspace's non-anchored rule does not cross the `.git`
        // boundary and the repository's own chain governs its subtree
        let mut paths = matched_paths(&result);
        paths.sort();
        let mut expected = vec![
            repo.join("README.md").to_string_lossy().into_owned(),
            repo.join("debug.log").to_string_lossy().into_owned(),
        ];
        expected.sort();
        assert_eq!(
            paths, expected,
            "naming the nested repository as `path` reaches its files"
        );
    }

    // -------------------------------------------------------------------------
    // Search-root expansion (pure argv assembly — no ripgrep involved)
    // -------------------------------------------------------------------------

    #[test]
    fn should_append_nested_repo_roots_as_extra_search_paths_when_expanding_roots() {
        // Given a workspace ignoring `agg/`, with a repository inside it
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        mark_repo(&root.join("agg/product-a"));

        // When the search roots are expanded for the resolver
        let roots =
            effective_search_roots(&SearchDomainResolver::new(), &search_params(root, "needle"));

        // Then the caller root stays first and its domain follows as an extra
        // argv path, in the same absolute form rg receives
        assert_eq!(
            roots,
            vec![root.to_path_buf(), root.join("agg/product-a")],
            "the nested repository joins the caller root as an extra search path"
        );
    }

    #[test]
    fn should_drop_a_nested_domain_covered_by_another_domain_when_expanding_roots() {
        // Given a repository holding a nested repository of its own
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let outer = root.join("agg/product-a");
        mark_repo(&outer);
        mark_repo(&outer.join("sub"));

        // When the search roots are expanded
        let roots =
            effective_search_roots(&SearchDomainResolver::new(), &search_params(root, "needle"));

        // Then only the covering domain is kept: the inner repository is
        // reachable through the outer domain's argv path
        assert_eq!(
            roots,
            vec![root.to_path_buf(), outer],
            "a domain inside another domain is not passed twice"
        );
    }

    #[test]
    fn should_skip_a_domain_that_vanished_after_discovery_when_expanding_roots() {
        // Given a resolver whose memo already holds the domain (ADR-3: the memo
        // lives as long as the process)
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        let repo = root.join("agg/product-a");
        mark_repo(&repo);
        let resolver = SearchDomainResolver::new();
        resolver.resolve(root);

        // And the repository removed afterwards
        std::fs::remove_dir_all(&repo).unwrap();

        // When the search roots are expanded
        let roots = effective_search_roots(&resolver, &search_params(root, "needle"));

        // Then the stale domain is not passed on: rg would otherwise fail the
        // whole search on the missing path
        assert_eq!(
            roots,
            vec![root.to_path_buf()],
            "a domain deleted after discovery must not break the search"
        );
    }

    #[test]
    fn should_keep_the_legacy_empty_search_path_when_expanding_roots() {
        // Given the default params, whose single path is the empty "rg's own
        // cwd" shape
        let params = SearchParams::default();

        // When the search roots are expanded
        let roots = effective_search_roots(&SearchDomainResolver::new(), &params);

        // Then the empty path is passed through untouched — there is no
        // directory whose domains could be resolved
        assert_eq!(roots, params.paths, "the legacy shape is preserved");
    }

    // -------------------------------------------------------------------------
    // Skipped ignored paths (the empty-result note's raw material, N2.1)
    // -------------------------------------------------------------------------

    #[test]
    fn should_report_unsearched_ignored_paths_relative_to_each_root() {
        // Given a workspace ignoring `target/` and `agg/`, where only part of
        // `agg/` holds a repository
        let workspace = repo_workspace("/target/\n/agg/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::create_dir_all(root.join("agg/infra")).unwrap();
        mark_repo(&root.join("agg/product-a"));

        // When the unsearched ignored paths are collected
        let skipped =
            unsearched_ignored_paths(&SearchDomainResolver::new(), &search_params(root, "needle"));

        // Then each root-relative directory no domain covers is reported, so
        // the note can name it as a search path
        assert_eq!(
            skipped,
            vec!["agg/infra".to_string(), "target".to_string()],
            "skipped paths are reported relative to the search root"
        );
    }

    #[test]
    fn should_report_no_unsearched_paths_when_ignored_files_are_included() {
        // Given the aggregate layout and a search that includes ignored files
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("agg/infra")).unwrap();
        let params = SearchParams {
            include_ignored: true,
            ..search_params(root, "needle")
        };

        // When the unsearched ignored paths are collected
        let skipped = unsearched_ignored_paths(&SearchDomainResolver::new(), &params);

        // Then nothing was skipped: the primary root already reaches every
        // path when every ignore source is off
        assert!(skipped.is_empty(), "nothing is skipped: {skipped:?}");
    }

    #[test]
    fn should_deduplicate_unsearched_paths_across_repeated_roots() {
        // Given a workspace whose root is named twice (a multi-path search that
        // names the same directory more than once), with part of the ignored
        // `agg/` holding a repository so the remainder is the widest skip
        let workspace = repo_workspace("/agg/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("agg/infra")).unwrap();
        mark_repo(&root.join("agg/product-a"));
        let mut params = search_params(root, "needle");
        params.paths = vec![root.to_path_buf(), root.to_path_buf()];

        // When the unsearched ignored paths are collected
        let skipped = unsearched_ignored_paths(&SearchDomainResolver::new(), &params);

        // Then the directory is reported once, so the note's count is the
        // number of distinct blind spots, not the number of root mentions
        assert_eq!(
            skipped,
            vec!["agg/infra".to_string()],
            "a path resolved from two roots must not duplicate"
        );
    }

    #[test]
    fn should_exclude_vcs_directories_and_pin_hidden_when_building_args() {
        // Given default params, When args are built,
        // Then hidden is always on, VCS dirs are excluded regardless of
        // include_ignored, and non-content modes get a column cap.
        let params = SearchParams {
            output_mode: "files".to_string(),
            pattern: "x".to_string(),
            ..Default::default()
        };
        let (args, _) = build_args(&params);

        // --hidden is always on (ts parity): hidden files are searched by
        // default, not only when include_ignored.
        assert!(args.windows(1).any(|w| w == ["--hidden"]), "args: {args:?}");

        // VCS directories are excluded unconditionally (spec .gitignore and
        // similar is always skipped), even with include_ignored=false.
        for dir in VCS_DIRECTORIES_TO_EXCLUDE {
            assert!(
                args.iter().any(|a| a == &format!("!{dir}")),
                "missing VCS exclusion for {dir}: {args:?}"
            );
        }

        // Non-content modes pin the 500-column cap so a huge single line cannot
        // blow up the per-path output (the cap is pointless in content mode,
        // where the actual match text must surface verbatim).
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--max-columns" && w[1] == "500"),
            "missing --max-columns 500: {args:?}"
        );
    }

    #[test]
    fn should_omit_max_columns_cap_in_content_mode_when_building_args() {
        // Given content mode, When args are built,
        // Then no --max-columns cap is applied — the match line must surface
        // verbatim so the model sees the real text.
        let params = SearchParams {
            output_mode: "content".to_string(),
            pattern: "x".to_string(),
            ..Default::default()
        };
        let (args, _) = build_args(&params);
        assert!(
            !args.iter().any(|a| a == "--max-columns"),
            "content mode must not cap columns: {args:?}"
        );
    }

    // -------------------------------------------------------------------------
    // WO-2: Windows .exe probing (parameterized, host-portable)
    // -------------------------------------------------------------------------

    /// Given a Windows PATH lookup, when only the `name.exe` candidate
    /// exists, then the probe still hits (WO-2) — a plain join would miss
    /// the installer-cached executable.
    #[test]
    fn should_probe_the_exe_suffix_on_windows_when_looking_up_a_path_candidate() {
        // Forward-slash Windows-style paths keep `Path` component semantics
        // identical on every host (backslashes are not separators on Unix).
        let hit = which_exists_on_path_with(
            &[PathBuf::from("C:/tools")],
            "rg",
            &|candidate: &Path| candidate.extension().map(|e| e == "exe").unwrap_or(false),
            true, // windows
        );
        assert!(hit, "the name.exe candidate must satisfy the Windows probe");
    }

    /// Given a Unix PATH lookup, when only the `name.exe` candidate exists,
    /// then the probe misses — the `.exe` suffix is never appended outside
    /// Windows (existing behavior preserved).
    #[test]
    fn should_miss_when_only_the_exe_candidate_exists_on_unix_lookups() {
        let hit = which_exists_on_path_with(
            &[PathBuf::from("/opt/tools")],
            "rg",
            &|candidate: &Path| candidate.extension().map(|e| e == "exe").unwrap_or(false),
            false, // unix
        );
        assert!(!hit, "the plain name must be the only Unix candidate");
    }

    /// Given the cached-rg fallback on Windows, when the candidate is
    /// derived, then it carries the `.exe` suffix (WO-2) — the installer
    /// caches `rg.exe`, so a plain `rg` join points at nothing.
    #[test]
    fn should_append_the_exe_suffix_to_the_cached_rg_candidate_on_windows() {
        let cached = cached_rg_path_with(|| Some(PathBuf::from("C:/Users/u")), true);
        assert_eq!(
            cached,
            Some(PathBuf::from("C:/Users/u").join("bin").join("rg.exe"))
        );
    }

    /// Given the cached-rg fallback on Unix, when the candidate is derived,
    /// then it stays the plain `rg` name (existing behavior preserved).
    #[test]
    fn should_keep_the_plain_name_for_the_cached_rg_candidate_on_unix() {
        let cached = cached_rg_path_with(|| Some(PathBuf::from("/home/u")), false);
        assert_eq!(
            cached,
            Some(PathBuf::from("/home/u").join("bin").join("rg"))
        );
    }

    #[test]
    fn should_accept_a_payload_predating_the_skipped_paths_field() {
        // Given a serialized search result from before the field existed
        let old_payload = r#"{"matches":[],"totalMatches":3,"truncated":false}"#;

        // When it is deserialized
        let result: SearchResult =
            serde_json::from_str(old_payload).expect("old payload must still deserialize");

        // Then the new field defaults to empty rather than failing the parse —
        // the empty-result note just never fires for such a payload
        assert_eq!(result.total_matches, 3);
        assert!(result.skipped_ignored_paths.is_empty());
    }
}

// ---------------------------------------------------------------------------
// Object-safe (dyn-compatible) mirror (zero-IO T13a)
// ---------------------------------------------------------------------------
