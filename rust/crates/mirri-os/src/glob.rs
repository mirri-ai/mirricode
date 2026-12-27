//! Glob-pattern file matching for the mirri execution environment.
//!
//! This module provides a [`GlobMatch`] trait that abstracts glob-based file
//! discovery behind an async interface, plus [`LocalGlob`] — a concrete
//! implementation backed by the [`ignore`] crate (the same library that powers
//! ripgrep) and [`globset`] for pattern compilation.
//!
//! The walker respects `.gitignore` rules by default; set
//! [`GlobParams::include_ignored`] to `true` to include ignored files.
//!
//! A search root is not necessarily one repository. Aggregate workspaces keep
//! independent repositories inside directories their own ignore chain excludes,
//! where a single walk would never see them. [`LocalGlob`] therefore resolves
//! the root into search domains ([`SearchDomainResolver`]) and walks the
//! primary domain plus each nested-repo domain, merging the results as one
//! set (architecture §2.2).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use globset::{GlobBuilder, GlobSetBuilder};
use ignore::{Walk, WalkBuilder};

use crate::path_access::PathAccess;
use crate::search_domain::SearchDomainResolver;

/// Parameters for a glob search.
///
/// Controls the pattern, root directory, and whether files excluded by
/// `.gitignore` / `.ignore` / `.git/info/exclude` should be included in the
/// results.
#[derive(Debug, Clone)]
pub struct GlobParams {
    /// Glob pattern (e.g. `**/*.rs`, `*.ts`, `src/**/*.test.ts`).
    ///
    /// Multiple patterns may be supplied as a comma-separated list; a file is
    /// included if it matches *any* of them.
    pub pattern: String,
    /// Root directory to search in.
    pub path: PathBuf,
    /// Include files excluded by `.gitignore`.
    pub include_ignored: bool,
    /// Soft walker-stop signal — **not** a result-set truncation.
    ///
    /// The search layer never truncates the collected result set. When
    /// non-zero, the walker stops as soon as `limit` matches have been
    /// collected (bounding traversal of large trees) and the stop point is
    /// reported as [`GlobResult::total_matched`] — the "enough collected"
    /// semantics: the full count is only known when `limit` is large enough
    /// or `0`. When `0`, collection is unbounded but guarded by the double
    /// hard cap ([`MAX_UNLIMITED_MATCHES`] matches /
    /// [`MAX_UNLIMITED_PATH_BYTES`] of accumulated relative-path bytes).
    pub limit: usize,
}

/// Result of a glob search.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GlobResult {
    /// Matched file paths, sorted newest-first (mtime descending) with the
    /// relative path (lexicographic ascending) as a tie-break.
    ///
    /// Paths are relative to the search root ([`GlobParams::path`]). The
    /// search layer never truncates this list.
    pub matches: Vec<String>,
    /// `true` when a hard cap ([`MAX_UNLIMITED_MATCHES`] or
    /// [`MAX_UNLIMITED_PATH_BYTES`], effective for `limit == 0`) stopped the
    /// walker — more matches existed than were collected.
    pub truncated: bool,
    /// Number of matches collected, after sensitive-file filtering.
    ///
    /// Sensitive files (secrets, keys, credentials) are filtered at collection
    /// time, so this total never discloses their existence. With a non-zero
    /// [`GlobParams::limit`] this is the walker stop point, not necessarily
    /// the full match count of the tree.
    pub total_matched: usize,
    /// Ignored directories that no search domain covers, relative to the
    /// search root (requirement N2.1).
    ///
    /// The empty-result note's raw material: a search that finds nothing while
    /// having skipped part of its own scope says so, and each path listed here
    /// can be searched by naming it explicitly. Directories only — a file is
    /// never a directory-level skip (N2.3). Empty when
    /// [`GlobParams::include_ignored`] is set (every ignore source is off, so
    /// the walk visits everything and nothing is skipped), when the root
    /// resolves no skipped directory, and on payloads that predate the field.
    #[serde(default)]
    pub skipped_ignored_paths: Vec<String>,
}

/// Hard cap on collected matches when [`GlobParams::limit`] is `0`
/// (unlimited): once this many matches are collected the walker stops and
/// [`GlobResult::truncated`] is set, preventing unbounded collection on huge
/// trees.
pub const MAX_UNLIMITED_MATCHES: usize = 10_000;

/// Hard cap on the accumulated `relative_path` byte length (a conservative
/// approximation of the rendered output size) when collecting with
/// [`GlobParams::limit`] == `0`.
pub const MAX_UNLIMITED_PATH_BYTES: usize = 1024 * 1024;

/// Async glob abstraction used by the agent engine.
///
/// All methods are async via RPITIT (return-position impl trait in trait), so
/// no `async-trait` macro is required. Implementors must be `Send + Sync`.
///
/// The `async_fn_in_trait` clippy lint is allowed because this trait is
/// intended for internal use within the runtime where the implementors
/// (`LocalGlob`, and future test doubles) produce `Send` futures via `tokio`.
#[allow(async_fn_in_trait)]
pub trait GlobMatch: Send + Sync {
    /// Search for files matching `params.pattern` under `params.path`.
    async fn glob(&self, params: &GlobParams) -> anyhow::Result<GlobResult>;
}

/// [`GlobMatch`] implementation backed by the host local filesystem via the
/// `ignore` crate.
///
/// The resolver is held as a field so its per-root memo survives across
/// searches (architecture ADR-3): discovery is paid once per process, not once
/// per glob.
#[derive(Debug, Default)]
pub struct LocalGlob {
    /// Resolves a search root into its disjoint search domains.
    resolver: SearchDomainResolver,
}

impl LocalGlob {
    /// Create a new `LocalGlob`.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Accumulates matches from every domain walk, keyed by the path relative to
/// the search root.
///
/// The key carries the path and the value the modification time, so a collected
/// match is one map entry. The domains form a disjoint union (architecture
/// ADR-6), so a key collision should not happen; deduplicating anyway keeps that
/// an invariant of the result rather than a property of the resolver, and it is
/// also what makes overlapping domains (a repository nested inside another
/// repository's domain) safe.
#[derive(Default)]
struct DomainMatches {
    /// Modification times by primary-root-relative path, so a file reachable
    /// from two domain walks is collected once.
    mtimes: HashMap<String, std::time::SystemTime>,
}

impl DomainMatches {
    /// Record `relative_path` if no domain collected it yet.
    ///
    /// Returns whether this call was the one that inserted it, so callers can
    /// keep the byte budget counting each path once.
    fn insert(&mut self, relative_path: String, mtime: std::time::SystemTime) -> bool {
        match self.mtimes.entry(relative_path) {
            Entry::Vacant(slot) => {
                slot.insert(mtime);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    fn len(&self) -> usize {
        self.mtimes.len()
    }

    /// The collected matches, as `(relative_path, mtime)` pairs.
    fn into_matches(self) -> Vec<(String, std::time::SystemTime)> {
        self.mtimes.into_iter().collect()
    }
}

/// Build the walker for one search domain.
///
/// The primary domain (empty `relative_root`) keeps the historical walker
/// configuration: a root walk with its full ignore chain. A nested domain pins
/// `parents(false)` and `require_git(false)` (architecture ADR-1) — its
/// visibility comes from its own ignore files, not from the workspace's, which
/// is the `.git` boundary the ignore chain does not cross.
fn domain_walk(primary_root: &Path, relative_root: &Path, include_ignored: bool) -> Walk {
    let mut builder = WalkBuilder::new(primary_root.join(relative_root));
    builder.hidden(false); // include hidden files
    if include_ignored {
        builder.ignore(false); // don't read .ignore
        builder.git_ignore(false); // don't read .gitignore
        builder.git_exclude(false); // don't read .git/info/exclude
        builder.git_global(false); // don't read global gitignore
    }
    if !relative_root.as_os_str().is_empty() {
        // The domain's own chain, not the workspace's: do not read ignore files
        // from parent directories, and apply the git ignore rules the domain
        // root holds without requiring a git boundary above it.
        builder.parents(false);
        builder.require_git(false);
    }
    builder.build()
}

impl GlobMatch for LocalGlob {
    async fn glob(&self, params: &GlobParams) -> anyhow::Result<GlobResult> {
        // Compile the glob pattern(s). A comma-separated list is split into
        // individual patterns and added to a single GlobSet so that a file is
        // included if it matches *any* pattern.
        let mut glob_set_builder = GlobSetBuilder::new();
        for raw_pattern in params.pattern.split(',') {
            let trimmed = raw_pattern.trim();
            if trimmed.is_empty() {
                continue;
            }
            // `*`/`?` must not cross path separators: a single `*` matches
            // only top-level entries (globset's default crosses separators).
            let glob = GlobBuilder::new(trimmed)
                .literal_separator(true)
                .build()
                .with_context(|| format!("failed to compile glob pattern: {trimmed}"))?;
            glob_set_builder.add(glob);
        }
        let glob_set = glob_set_builder
            .build()
            .map_err(|e| anyhow!("failed to build glob set: {e}"))?;

        let root = params.path.clone();

        // Sensitive files (secrets, keys, credentials) are filtered here at
        // collection time, so neither the returned matches nor the reported
        // total can disclose their existence. The tool layer keeps its own
        // filter as a second defense line. One filter anchored at the primary
        // root serves every domain: matching and filtering both use the path
        // relative to the root the caller named.
        let sensitive_filter = PathAccess::new(root.clone());

        // Effective walker-stop bound. A non-zero limit is a soft stop (the
        // result set itself is never truncated); a zero limit means unbounded,
        // guarded by the double hard cap.
        let effective_limit = if params.limit == 0 {
            MAX_UNLIMITED_MATCHES
        } else {
            params.limit
        };

        // Resolve the root into search domains. With `include_ignored` every
        // ignore source is off, so the primary walk already visits everything
        // the root holds — there is nothing a domain could add, and nothing is
        // skipped for the empty-result note to explain.
        let (nested_repo_roots, skipped_ignored_paths) = if params.include_ignored {
            (Vec::new(), Vec::new())
        } else {
            let domains = self.resolver.resolve(&root);
            let skipped = domains
                .skipped_ignored_paths
                .iter()
                .map(|relative| relative.to_string_lossy().into_owned())
                .collect();
            (domains.nested_repo_roots, skipped)
        };

        // Collect matching files with their modification times, stopping at
        // the effective walker bound. Because the `ignore` walker's parallel
        // directory traversal order is not deterministic, the collected subset
        // at the stop point is a prefix of the tree in walk order, not in
        // relevance order — the count, not the selection, is what the stop
        // bound guarantees. The bound spans all domains: it bounds the whole
        // result, not each walk.
        let mut collected = DomainMatches::default();
        let mut path_bytes: usize = 0;
        let mut truncated = false;

        // The primary domain keeps an empty relative root; nested domains carry
        // theirs so their matches stay addressable from the search root.
        let domain_roots = std::iter::once(PathBuf::new()).chain(nested_repo_roots);

        'domains: for relative_root in domain_roots {
            let domain_root = root.join(&relative_root);
            let walker = domain_walk(&root, &relative_root, params.include_ignored);

            for entry in walker {
                let entry = entry.context("error while walking directory tree")?;

                // Only regular files are matched — directories are skipped.
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }

                // Match the path relative to the search root against the glob
                // set: the pattern means what it meant before domains existed,
                // wherever in the workspace the file lives.
                let inside_domain = entry
                    .path()
                    .strip_prefix(&domain_root)
                    .unwrap_or(entry.path());
                let relative = relative_root.join(inside_domain);
                if !glob_set.is_match(&relative) {
                    continue;
                }

                // Sensitive files never surface in the results or the totals.
                if sensitive_filter.is_sensitive(&relative) {
                    continue;
                }

                // Retrieve the modification time from the DirEntry metadata.
                // `ignore::DirEntry::metadata` returns `Ok` for normal files
                // (it follows symlinks); if it fails we fall back to the epoch
                // so the file still appears, just sorted last.
                let mtime = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(std::time::UNIX_EPOCH);

                let relative_path = relative.to_string_lossy().into_owned();

                // A path another domain already collected is not counted again.
                if collected.insert(relative_path.clone(), mtime) {
                    path_bytes = path_bytes.saturating_add(relative_path.len());
                }

                // Walker stop conditions. A non-zero limit stops collection
                // early (bounding tree traversal) — that is an optimization,
                // not a truncation of the result set. The zero-limit
                // (unbounded) case stops only at the double hard cap, where
                // `truncated` marks that more matches existed.
                if collected.len() >= effective_limit {
                    if params.limit == 0 {
                        truncated = true;
                    }
                    break 'domains;
                }
                if params.limit == 0 && path_bytes >= MAX_UNLIMITED_PATH_BYTES {
                    truncated = true;
                    break 'domains;
                }
            }
        }

        let mut collected = collected.into_matches();

        // Sort newest-first, breaking mtime ties by relative path
        // (lexicographic ascending) so the order is deterministic.
        collected.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let total_matched = collected.len();
        let matches = collected.into_iter().map(|(path, _)| path).collect();

        Ok(GlobResult {
            matches,
            truncated,
            total_matched,
            skipped_ignored_paths,
        })
    }
}

// ---------------------------------------------------------------------------
// Object-safe (dyn-compatible) mirror (zero-IO T13a)
// ---------------------------------------------------------------------------

/// Object-safe (dyn-compatible) mirror of [`GlobMatch`].
///
/// The RPITIT trait cannot be used as `dyn GlobMatch`, so provider injection
/// goes through this erased twin: the one method returns a boxed `Send`
/// future instead. [`LocalGlob`] implements both; test doubles implement
/// only this trait.
pub trait DynGlobMatch: Send + Sync {
    /// Search for files matching `params.pattern` under `params.path`.
    fn glob<'a>(&'a self, params: &'a GlobParams) -> DynGlobFuture<'a>;
}

/// The boxed future returned by [`DynGlobMatch::glob`].
pub type DynGlobFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<GlobResult>> + Send + 'a>>;

/// [`DynGlobMatch`] implementation delegating to [`LocalGlob`]'s
/// [`GlobMatch`] method (the RPITIT future is `Send`, so it boxes directly).
impl DynGlobMatch for LocalGlob {
    fn glob<'a>(&'a self, params: &'a GlobParams) -> DynGlobFuture<'a> {
        Box::pin(<Self as GlobMatch>::glob(self, params))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// Create a workspace that is itself a git repository with the given
    /// `.gitignore`.
    ///
    /// The main-domain ignore chain only takes effect inside a repository
    /// (`require_git` defaults to true), so the fixture root needs a `.git`
    /// directory for its rules to be read at all.
    fn workspace(gitignore: &str) -> tempfile::TempDir {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join(".git")).expect("main .git");
        std::fs::write(workspace.path().join(".gitignore"), gitignore).expect(".gitignore");
        workspace
    }

    /// Write `relative` under `root`, creating parent directories as needed.
    fn write_file(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(path, content).expect("file");
    }

    /// Mark `relative` as a nested repository root.
    ///
    /// A `.git` *directory* is the detection signal (spec D-N2 / ADR-2), so no
    /// `git init` is needed.
    fn nested_repo(root: &Path, relative: &str) {
        std::fs::create_dir_all(root.join(relative).join(".git")).expect("nested .git");
    }

    /// Run a glob over `root` with the default settings (ignore chain on,
    /// unlimited collection).
    async fn glob(root: &Path, pattern: &str) -> GlobResult {
        <LocalGlob as GlobMatch>::glob(
            &LocalGlob::new(),
            &GlobParams {
                pattern: pattern.to_string(),
                path: root.to_path_buf(),
                include_ignored: false,
                limit: 0,
            },
        )
        .await
        .expect("glob should succeed")
    }

    #[tokio::test]
    async fn should_match_only_top_level_entries_when_the_pattern_is_a_single_star() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "top level\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
        std::fs::write(tmp.path().join("sub/b.txt"), "nested\n").unwrap();

        let result = <LocalGlob as GlobMatch>::glob(
            &LocalGlob::new(),
            &GlobParams {
                pattern: "*".to_string(),
                path: tmp.path().to_path_buf(),
                include_ignored: false,
                limit: 0,
            },
        )
        .await
        .expect("glob should succeed");

        assert_eq!(result.matches, vec!["a.txt"], "{:?}", result.matches);
    }

    #[tokio::test]
    async fn should_match_files_inside_nested_repos_from_workspace_root() {
        let workspace = workspace("/agg/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        write_file(root, "agg/product-a/README.md", "# product a\n");

        let result = glob(root, "**/*.md").await;

        assert!(
            result
                .matches
                .iter()
                .any(|m| m == "agg/product-a/README.md"),
            "a file inside a repository under an ignored directory is visible, \
             reported relative to the search root: {:?}",
            result.matches
        );
    }

    #[tokio::test]
    async fn should_apply_nested_repos_own_ignore_chain_inside_nested_repos() {
        let workspace = workspace("/agg/\n*.log\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        write_file(root, "agg/product-a/.gitignore", "/node_modules/\n");
        write_file(root, "agg/product-a/debug.log", "log line\n");
        write_file(
            root,
            "agg/product-a/node_modules/pkg.js",
            "module.exports = {};\n",
        );

        let result = glob(root, "**/*").await;

        assert!(
            result
                .matches
                .iter()
                .any(|m| m == "agg/product-a/debug.log"),
            "the workspace's non-anchored `*.log` rule does not cross the nested \
             repository's `.git` boundary: {:?}",
            result.matches
        );
        assert!(
            !result
                .matches
                .iter()
                .any(|m| m.ends_with("node_modules/pkg.js")),
            "the nested repository's own ignore chain still applies: {:?}",
            result.matches
        );
    }

    #[tokio::test]
    async fn should_keep_single_repo_workspace_byte_identical() {
        let workspace = workspace("/target/\n");
        let root = workspace.path();
        write_file(root, "target/x.txt", "build output\n");
        write_file(root, "src/a.txt", "source\n");

        let result = glob(root, "**/*").await;

        let mut matches = result.matches.clone();
        matches.sort();
        assert_eq!(
            matches,
            vec![".gitignore", "src/a.txt"],
            "a workspace without nested repos sees exactly what it saw before \
             domains existed: no build-output files, no new entries"
        );
        assert_eq!(result.total_matched, 2);
        assert!(!result.truncated);
    }

    #[tokio::test]
    async fn should_not_double_count_when_domains_overlap() {
        let workspace = workspace("/agg/\n");
        let root = workspace.path();
        // A repository nested inside another repository's domain: the inner
        // file is reachable from both domain walks.
        nested_repo(root, "agg/product-a");
        write_file(root, "agg/product-a/README.md", "# product a\n");
        nested_repo(root, "agg/product-a/sub");
        write_file(root, "agg/product-a/sub/lib.rs", "pub fn f() {}\n");

        let result = glob(root, "**/*").await;

        let mut unique = result.matches.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            result.matches.len(),
            unique.len(),
            "no path is collected twice, whichever domains it belongs to: {:?}",
            result.matches
        );
        assert_eq!(
            result.total_matched,
            unique.len(),
            "the total counts the deduplicated set: {:?}",
            result.matches
        );
        for expected in ["agg/product-a/README.md", "agg/product-a/sub/lib.rs"] {
            assert!(
                unique.iter().any(|m| m == expected),
                "{expected} is collected exactly once: {:?}",
                result.matches
            );
        }
    }

    #[tokio::test]
    async fn should_report_skipped_ignored_paths_relative_to_the_search_root() {
        let workspace = workspace("/target/\n/agg/\n");
        let root = workspace.path();
        write_file(root, "target/x.txt", "build output\n");
        write_file(root, "agg/infra/config.yaml", "a: 1\n");
        nested_repo(root, "agg/product-a");

        let result = glob(root, "*.rs").await;

        assert!(result.matches.is_empty());
        assert_eq!(
            result.skipped_ignored_paths,
            vec!["agg/infra".to_string(), "target".to_string()],
            "the directories no domain covers are reported relative to the root, \
             so the tool layer can name them as search paths"
        );
    }

    #[tokio::test]
    async fn should_search_an_explicitly_named_ignored_directory_holding_no_repository() {
        // Given a workspace whose ignore chain prunes `agg/`, holding a plain
        // (repository-free) directory under it and a workspace-level
        // non-anchored `*.log` rule
        let workspace = workspace("/agg/\n*.log\n");
        let root = workspace.path();
        write_file(root, "agg/infra/notes.md", "needle in the infra notes\n");
        write_file(root, "agg/infra/debug.log", "needle in the log\n");

        // When Glob names that ignored directory as its search root
        let result = glob(&root.join("agg/infra"), "**/*").await;

        // Then the directory is searched — the note's action works — while the
        // workspace's non-anchored rule still filters inside it: naming a path
        // lifts the directory-level skip, not the ignore chain (V2)
        assert!(
            result.matches.iter().any(|m| m == "notes.md"),
            "an explicitly named ignored directory is searched: {:?}",
            result.matches
        );
        assert!(
            !result.matches.iter().any(|m| m == "debug.log"),
            "the workspace's non-anchored `*.log` rule still applies inside the \
             named non-repository path: {:?}",
            result.matches
        );
    }

    #[tokio::test]
    async fn should_report_no_skipped_paths_when_ignored_files_are_included() {
        let workspace = workspace("/target/\n");
        let root = workspace.path();
        write_file(root, "target/x.txt", "build output\n");

        let result = <LocalGlob as GlobMatch>::glob(
            &LocalGlob::new(),
            &GlobParams {
                pattern: "*.rs".to_string(),
                path: root.to_path_buf(),
                include_ignored: true,
                limit: 0,
            },
        )
        .await
        .expect("glob should succeed");

        assert!(
            result.skipped_ignored_paths.is_empty(),
            "with every ignore source off the walk visits everything, so nothing \
             is skipped: {:?}",
            result.skipped_ignored_paths
        );
    }

    #[test]
    fn should_accept_a_payload_predating_the_skipped_paths_field() {
        // Given a serialized glob result from before the field existed
        let old_payload = r#"{"matches":["src/a.rs"],"truncated":false,"total_matched":1}"#;

        // When it is deserialized
        let result: GlobResult =
            serde_json::from_str(old_payload).expect("old payload must still deserialize");

        // Then the new field defaults to empty rather than failing the parse —
        // the empty-result note just never fires for such a payload
        assert_eq!(result.total_matched, 1);
        assert!(result.skipped_ignored_paths.is_empty());
    }
}
