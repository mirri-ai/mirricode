//! Search-domain discovery for aggregate workspaces.
//!
//! An aggregate workspace keeps independent product repositories inside
//! directories that the workspace's own ignore rules exclude. The main-domain
//! walk prunes those directories, so their contents are invisible to Glob and
//! Grep unless something finds them first. [`SearchDomainResolver`] is that
//! something: it resolves a search root into a [`SearchDomainSet`] — the
//! primary domain plus every nested repository discovered under the ignored
//! directories, as a disjoint union.
//!
//! Discovery runs in two phases (architecture §2.1):
//!
//! 1. **Main-domain traversal** — walk the search root with the ignore chain
//!    the search itself applies, recording every directory that chain excludes.
//!    The traversal prunes at those directories, exactly like the main domain.
//! 2. **Bounded drill-down** — probe each recorded directory for a `.git`
//!    directory, up to [`MAX_DISCOVERY_DEPTH`] levels below it. A hit becomes a
//!    nested-repo domain; whatever the probe leaves unaccounted for is reported
//!    as a skipped ignored path, which is the empty-result note's raw material.
//!
//! Results are memoized per search root for the life of the resolver
//! (architecture ADR-3): discovery is paid once per process, at the price of a
//! repository added later staying invisible until the next process start.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;

/// The name of the directory whose presence marks a repository root.
const GIT_DIRECTORY: &str = ".git";

/// Number of directory levels below an ignored directory that the drill-down
/// probes for a `.git` directory (architecture ADR-2).
///
/// Depth 1 is a direct child of the ignored directory, so a repository at
/// `<ignored>/<product>/.git` is inside the cap while one at
/// `<ignored>/a/b/c/d/e/.git` (depth 5) is not.
pub const MAX_DISCOVERY_DEPTH: usize = 4;

/// Wall-clock ceiling for the drill-down phase (requirement N1.6 / V10).
///
/// The requirement's other half — 20% of a single search — cannot be measured
/// here (the resolver does not know the search duration), so the absolute
/// ceiling is the half that applies.
pub const DRILL_DOWN_BUDGET: Duration = Duration::from_millis(100);

/// The visible scope of one search, resolved from its root.
///
/// The domains form a disjoint union (ADR-6): the primary domain is the search
/// root walked with its own ignore chain, and each nested-repo root is walked
/// with *its* chain. Parts of an ignored directory that contain no repository
/// belong to no domain — they are listed in [`Self::skipped_ignored_paths`]
/// instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchDomainSet {
    /// The search root as it was passed in: the primary domain.
    pub primary_root: PathBuf,
    /// Directories holding a `.git` directory, relative to
    /// [`Self::primary_root`], discovered under the ignored directories.
    pub nested_repo_roots: Vec<PathBuf>,
    /// Ignored directories that no domain covers, relative to
    /// [`Self::primary_root`] (requirement N2.1).
    ///
    /// The unit is the directory: files are never listed, and a path listed
    /// here is the widest unsearched directory of its branch.
    pub skipped_ignored_paths: Vec<PathBuf>,
    /// `true` when the drill-down exhausted its wall-clock budget before
    /// probing every ignored directory (requirement N1.6).
    ///
    /// The directories it did not reach are in
    /// [`Self::skipped_ignored_paths`], and a nested repository among them was
    /// not discovered — the result reports the gap instead of hiding it.
    pub budget_exceeded: bool,
}

/// Memoizing resolver from a search root to its [`SearchDomainSet`].
///
/// One resolver is meant to live as long as the search provider that owns it
/// (`LocalGlob`, `RipgrepSearch`): it is `Send + Sync` and resolves through
/// `&self`, so providers hold it as a plain field.
#[derive(Debug, Default)]
pub struct SearchDomainResolver {
    /// Resolved domain sets, keyed by the root as it was passed in.
    memo: Mutex<HashMap<PathBuf, Arc<SearchDomainSet>>>,
}

impl SearchDomainResolver {
    /// Create a resolver with an empty memo.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve `root` into its search-domain set, reusing the memoized result
    /// when this root was resolved before.
    ///
    /// The memo is per process and deliberately not invalidated (ADR-3): a
    /// repository added after the first resolution stays invisible until the
    /// next process start.
    pub fn resolve(&self, root: &Path) -> SearchDomainSet {
        if let Some(resolved) = self.memo().get(root) {
            return resolved.as_ref().clone();
        }

        // Resolve outside the lock: two threads racing on the same root do the
        // work twice and still agree on the answer, which is cheaper than
        // holding the memo across a directory walk.
        let resolved = Arc::new(discover(root));
        let mut memo = self.memo();
        Arc::clone(memo.entry(root.to_path_buf()).or_insert(resolved))
            .as_ref()
            .clone()
    }

    /// Lock the memo, recovering from a poisoned mutex.
    ///
    /// Poisoning only means another thread panicked while holding the lock; the
    /// memo carries no invariant that such a panic could have broken, so
    /// recovering keeps one failed resolution from disabling search for the
    /// rest of the process.
    fn memo(&self) -> MutexGuard<'_, HashMap<PathBuf, Arc<SearchDomainSet>>> {
        self.memo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Resolve `root` with the production budget.
fn discover(root: &Path) -> SearchDomainSet {
    discover_with_budget(root, DRILL_DOWN_BUDGET)
}

/// Resolve `root`, spending at most `budget` on the drill-down phase.
///
/// Split out from [`discover`] so tests can exhaust the budget deterministically
/// instead of racing a real clock.
fn discover_with_budget(root: &Path, budget: Duration) -> SearchDomainSet {
    let ignored_directories = collect_ignored_directories(root);

    let mut discovery = Discovery {
        repos: BTreeSet::new(),
        unsearched: BTreeSet::new(),
        budget_exceeded: false,
    };

    // The budget governs the drill-down, not the main-domain traversal: the
    // requirement bounds the cost of 拆域 on top of a walk the search performs
    // anyway (architecture ADR-7), and phase one is that walk.
    let deadline = Instant::now() + budget;
    for ignored in ignored_directories {
        let absolute = root.join(&ignored);
        if !discovery.drill_down(&absolute, &ignored, 0, false, deadline) {
            discovery.unsearched.insert(ignored);
        }
    }

    SearchDomainSet {
        primary_root: root.to_path_buf(),
        nested_repo_roots: discovery.repos.into_iter().collect(),
        skipped_ignored_paths: maximal_paths(discovery.unsearched),
        budget_exceeded: discovery.budget_exceeded,
    }
}

/// Phase one: the directories the root's own ignore chain excludes, relative to
/// the root.
///
/// The chain is the one the main-domain walk uses — all four ignore sources,
/// git boundaries respected, hidden files included (`hidden(false)`, as in the
/// Glob walker). It is queried per path through [`WalkBuilder::build_matchers`]
/// rather than walked, because a pruning walk never yields the directories it
/// pruned, and those are exactly what phase two needs.
fn collect_ignored_directories(root: &Path) -> Vec<PathBuf> {
    let mut builder = WalkBuilder::new(root);
    builder.hidden(false);
    let mut matchers = builder.build_matchers();

    let mut ignored = Vec::new();
    let Some(matcher) = matchers.first_mut() else {
        return ignored;
    };

    // Explicit stack instead of recursion: tree depth is bounded by the
    // filesystem, not by us, and a search tool should not blow the stack on a
    // pathological layout.
    let mut pending: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for name in child_directory_names(&root.join(&relative)) {
            if name == GIT_DIRECTORY {
                // VCS metadata never holds a searchable domain root and its
                // object tree is the worst thing to descend into.
                continue;
            }
            let child = relative.join(&name);
            if matcher.matched(&child, true).is_ignore() {
                ignored.push(child);
                continue; // pruned: the main domain does not descend either
            }
            pending.push(child);
        }
    }
    ignored
}

/// The directories the drill-down found under the ignored directories, and what
/// it could not account for.
struct Discovery {
    /// Nested-repo roots, relative to the search root.
    repos: BTreeSet<PathBuf>,
    /// Directories that are candidates for "skipped ignored path": no domain
    /// covers them and nothing ran inside them.
    unsearched: BTreeSet<PathBuf>,
    /// Whether the drill-down ran out of budget.
    budget_exceeded: bool,
}

impl Discovery {
    /// Probe `absolute` (`relative` to the search root) for a repository and
    /// recurse into its subdirectories.
    ///
    /// Returns whether this subtree holds a nested-repo domain. The caller uses
    /// that answer to record the widest unsearched directory of each branch:
    /// nothing is recorded while a domain is in sight, and `inside_domain`
    /// suppresses records for everything under a repository root — noise
    /// inside a searched repository is not a search blind spot (N2.1).
    fn drill_down(
        &mut self,
        absolute: &Path,
        relative: &Path,
        depth: usize,
        inside_domain: bool,
        deadline: Instant,
    ) -> bool {
        // The budget is an honest boundary: a directory reached after the
        // deadline is reported as skipped, never silently treated as empty.
        if Instant::now() >= deadline {
            self.budget_exceeded = true;
            return false;
        }

        let is_repo_root = absolute.join(GIT_DIRECTORY).is_dir();
        if is_repo_root {
            self.repos.insert(relative.to_path_buf());
        }
        if depth >= MAX_DISCOVERY_DEPTH {
            // Depth cap: nothing below this level is probed, so a repository
            // deeper than this is not discovered (ADR-2, honest boundary).
            return is_repo_root;
        }

        let inside_domain = inside_domain || is_repo_root;
        let mut found_domain = is_repo_root;
        for name in child_directory_names(absolute) {
            if name == GIT_DIRECTORY {
                continue;
            }
            let child_relative = relative.join(&name);
            let child_absolute = absolute.join(&name);
            if self.drill_down(
                &child_absolute,
                &child_relative,
                depth + 1,
                inside_domain,
                deadline,
            ) {
                found_domain = true;
            } else if !inside_domain {
                self.unsearched.insert(child_relative);
            }
        }
        found_domain
    }
}

/// Reduce candidate paths to the widest ones.
///
/// A candidate with a candidate ancestor is covered by that ancestor and is
/// dropped, so a repository-free ignored directory is reported once rather than
/// once per level of its tree. [`BTreeSet`] iterates lexicographically by path
/// component, which visits an ancestor before its descendants.
fn maximal_paths(candidates: BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut maximal: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if maximal.iter().any(|kept| candidate.starts_with(kept)) {
            continue;
        }
        maximal.push(candidate);
    }
    maximal
}

/// The subdirectory names of `directory`, sorted by name.
///
/// Non-directories are dropped (the probe is directory-granular) and symlinks
/// are not followed, matching the walker's default `follow_links(false)`.
/// An unreadable directory yields nothing: discovery is best-effort, and a
/// directory it cannot read stays unsearched — which is what the caller records.
fn child_directory_names(directory: &Path) -> Vec<OsString> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<OsString> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    // layer: T1 — real filesystem through throwaway tempdirs; no real time,
    // network, or subprocess, and no wall-clock assertion (the budget test
    // passes a zero budget instead of racing a clock).
    use super::*;

    /// Create a main workspace that is itself a repository.
    ///
    /// The root needs a `.git` for `.gitignore` to take effect at all: the
    /// ignore chain follows git's own scoping (`require_git` defaults to true),
    /// which is why the main-domain walk sees the same rules a user would.
    fn main_workspace(gitignore: &str) -> tempfile::TempDir {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join(GIT_DIRECTORY)).expect("main .git");
        std::fs::write(workspace.path().join(".gitignore"), gitignore).expect(".gitignore");
        workspace
    }

    /// Mark `relative` as a repository root, with a file inside so the directory
    /// is never empty.
    fn nested_repo(workspace: &Path, relative: &str) {
        let root = workspace.join(relative);
        std::fs::create_dir_all(root.join(GIT_DIRECTORY)).expect("nested .git");
        std::fs::write(root.join("main.rs"), "fn main() {}\n").expect("nested file");
    }

    fn relative(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn should_discover_nested_repos_under_ignored_dirs() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        std::fs::create_dir_all(root.join("agg/infra/normal-dir")).unwrap();
        std::fs::write(root.join("agg/infra/normal-dir/config.yaml"), "a: 1\n").unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert_eq!(
            domains.nested_repo_roots,
            relative(&["agg/product-a"]),
            "the repository under the ignored directory is a domain root"
        );
        assert_eq!(
            domains.skipped_ignored_paths,
            relative(&["agg/infra"]),
            "the non-repository part of a mixed ignored directory stays invisible"
        );
        assert_eq!(domains.primary_root.as_path(), root);
        assert!(!domains.budget_exceeded);
    }

    #[test]
    fn should_keep_non_repo_ignored_dirs_invisible_and_skipped() {
        let workspace = main_workspace("/target/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("target/artifacts")).unwrap();
        std::fs::write(root.join("target/artifacts/build.bin"), "bin").unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert!(
            domains.nested_repo_roots.is_empty(),
            "a build-output directory holds no repository, so no domain is split off: {:?}",
            domains.nested_repo_roots
        );
        assert_eq!(
            domains.skipped_ignored_paths,
            relative(&["target"]),
            "the ignored directory itself is the recorded skip, not its subdirectories"
        );
    }

    #[test]
    fn should_not_resolve_repos_deeper_than_the_discovery_depth_cap() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("agg/a/b/c/d/e")).unwrap();
        std::fs::create_dir_all(root.join("agg/a/b/c/d/e/.git")).unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert!(
            domains.nested_repo_roots.is_empty(),
            "a repository five levels below the ignored directory is beyond the cap: {:?}",
            domains.nested_repo_roots
        );
        assert_eq!(
            domains.skipped_ignored_paths,
            relative(&["agg"]),
            "the unsearched part is reported at the widest granularity: the ignored directory"
        );
    }

    #[test]
    fn should_discover_a_repo_exactly_at_the_discovery_depth_cap() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("agg/a/b/c/d")).unwrap();
        std::fs::create_dir_all(root.join("agg/a/b/c/d/.git")).unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert_eq!(
            domains.nested_repo_roots,
            relative(&["agg/a/b/c/d"]),
            "depth 4 is inside the cap, so the cap is inclusive"
        );
        assert!(domains.skipped_ignored_paths.is_empty());
    }

    #[test]
    fn should_deduplicate_when_discovered_domains_overlap() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        nested_repo(root, "agg/product-a/sub");

        let domains = SearchDomainResolver::new().resolve(root);

        assert_eq!(
            domains.nested_repo_roots,
            relative(&["agg/product-a", "agg/product-a/sub"]),
            "both repository roots are collected, each exactly once"
        );
        assert!(
            domains.skipped_ignored_paths.is_empty(),
            "nothing under a repository root is a blind spot: {:?}",
            domains.skipped_ignored_paths
        );
    }

    #[test]
    fn should_return_empty_domain_set_for_a_plain_workspace() {
        let workspace = main_workspace("");
        std::fs::write(workspace.path().join("main.rs"), "fn main() {}\n").unwrap();
        std::fs::create_dir_all(workspace.path().join("src")).unwrap();

        let domains = SearchDomainResolver::new().resolve(workspace.path());

        assert!(domains.nested_repo_roots.is_empty());
        assert!(domains.skipped_ignored_paths.is_empty());
        assert!(!domains.budget_exceeded);
    }

    #[test]
    fn should_not_record_paths_inside_a_discovered_repo_as_skipped() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        std::fs::create_dir_all(root.join("agg/product-a/src/deep")).unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert_eq!(domains.nested_repo_roots, relative(&["agg/product-a"]));
        assert!(
            domains.skipped_ignored_paths.is_empty(),
            "noise inside a searched repository is not a search blind spot: {:?}",
            domains.skipped_ignored_paths
        );
    }

    #[test]
    fn should_not_record_a_file_named_like_an_ignored_directory() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        // A *file* named `agg` matching a directory-shaped rule. The skip list
        // is directory-granular (N2.1): a file is never a skipped path.
        std::fs::write(root.join("agg"), "not a directory\n").unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert!(domains.nested_repo_roots.is_empty());
        assert!(
            domains.skipped_ignored_paths.is_empty(),
            "a file is not a directory-level skip: {:?}",
            domains.skipped_ignored_paths
        );
    }

    #[test]
    fn should_not_treat_a_git_file_as_a_repo_root_when_the_signal_is_a_directory() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        // `git submodule` / `git worktree` write `.git` as a *file*. Spec D-N2
        // and ADR-2 pin the signal to a `.git` directory, so such a directory
        // is not discovered as a domain — an honest boundary, not an oversight.
        std::fs::create_dir_all(root.join("agg/checked-out")).unwrap();
        std::fs::write(
            root.join("agg/checked-out/.git"),
            "gitdir: ../.git/modules/x\n",
        )
        .unwrap();

        let domains = SearchDomainResolver::new().resolve(root);

        assert!(
            domains.nested_repo_roots.is_empty(),
            "a `.git` file does not mark a domain root: {:?}",
            domains.nested_repo_roots
        );
        assert_eq!(domains.skipped_ignored_paths, relative(&["agg"]));
    }

    #[test]
    fn should_return_cached_result_for_the_same_root_within_the_process() {
        let workspace = main_workspace("/agg/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");

        let resolver = SearchDomainResolver::new();
        let first = resolver.resolve(root);

        // A repository added after the first resolution is stale by design
        // (ADR-3): the memo lives as long as the process.
        nested_repo(root, "agg/product-b");
        let second = resolver.resolve(root);

        assert_eq!(first, second);
        assert_eq!(second.nested_repo_roots, relative(&["agg/product-a"]));
    }

    #[test]
    fn should_record_ignored_dirs_as_skipped_when_the_drill_down_budget_is_exhausted() {
        let workspace = main_workspace("/agg/\n/target/\n");
        let root = workspace.path();
        nested_repo(root, "agg/product-a");
        std::fs::create_dir_all(root.join("target/artifacts")).unwrap();

        let domains = discover_with_budget(root, Duration::ZERO);

        assert!(domains.budget_exceeded, "the exhausted budget is reported");
        assert!(
            domains.nested_repo_roots.is_empty(),
            "no probe ran, so no repository was discovered: {:?}",
            domains.nested_repo_roots
        );
        assert_eq!(
            domains.skipped_ignored_paths,
            relative(&["agg", "target"]),
            "every unprobed ignored directory is reported as skipped"
        );
    }

    #[test]
    fn should_be_send_and_sync_when_shared_by_search_providers() {
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send_sync::<SearchDomainResolver>();
        assert_send_sync::<SearchDomainSet>();
    }
}
