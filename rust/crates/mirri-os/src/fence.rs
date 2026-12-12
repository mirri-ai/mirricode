//! Command fence: OS-level file-write confinement for command execution
//! (P-006 / SDR-001, M0 macOS prototype).
//!
//! The fence is a *mechanism* in [`crate::process`]: when
//! [`crate::process::ExecOptions::fence`] is `Some`, the spawned command
//! tree's file WRITES are confined to the allow roots (reads stay open). The
//! *policy* (which modes fence, where roots come from) lives in the caller —
//! `BashTool` for M0. See docs/specs/execution-environment-os-sandbox-proposal.md.

use std::path::{Path, PathBuf};

/// The fence policy carried on [`crate::process::ExecOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandFence {
    /// Directories whose subtree the command tree may write. Raw
    /// (possibly non-canonical) spellings — the profile expands them via
    /// [`expand_allow_roots`].
    pub allow_roots: Vec<PathBuf>,
}

/// Expand raw allow roots into the profile's effective list: every root in
/// its given spelling AND its canonical form (macOS `/tmp` vs
/// `/private/tmp`), plus the OS temp dir (both spellings) and `/tmp` on
/// unix — temp writes are legitimate command behavior (`mktemp`), not
/// escapes. Deduplicated, order-preserving.
///
/// `Path::canonicalize` resolves only the PARENT of its argument: for a
/// temp dir that already exists (it always does) the "canonical" form is
/// the lexical path with a trailing slash, not the symlink-free spelling.
/// The alias a command actually writes through is therefore resolved one
/// level up, with the final component re-appended — on macOS `/tmp` only
/// becomes writable when its `/private/tmp` target is allowed, and an
/// existing allow root spelled with any trailing slash must not swallow
/// the expanded spelling that Seatbelt would match.
pub fn expand_allow_roots(raw: &[PathBuf]) -> Vec<PathBuf> {
    fn push_unique(expanded: &mut Vec<PathBuf>, path: PathBuf) {
        if !expanded.contains(&path) {
            expanded.push(path);
        }
    }

    /// Resolve symlinks in the path's parent, keeping the final component.
    fn resolve_via_parent(path: &Path) -> Option<PathBuf> {
        let parent = path.parent()?;
        let resolved_parent = parent.canonicalize().ok()?;
        Some(match path.file_name() {
            Some(name) => resolved_parent.join(name),
            None => resolved_parent,
        })
    }

    /// A path that is safe as an SBPL `(subpath ...)` target: trailing
    /// separators dropped. `/` itself collapses to `/`, which never matches
    /// unless the whole filesystem is intended.
    fn subpath_form(path: &Path) -> PathBuf {
        let trimmed = path.to_string_lossy();
        let trimmed = trimmed.trim_end_matches('/');
        if trimmed.is_empty() {
            PathBuf::from("/")
        } else {
            PathBuf::from(trimmed)
        }
    }

    fn push_spellings(expanded: &mut Vec<PathBuf>, path: &Path) {
        push_unique(expanded, path.to_path_buf());
        push_unique(expanded, subpath_form(path));
        if let Ok(canonical) = path.canonicalize() {
            push_unique(expanded, canonical);
        }
        if let Some(resolved) = resolve_via_parent(path) {
            push_unique(expanded, resolved);
        }
    }

    let mut expanded: Vec<PathBuf> = Vec::new();
    for root in raw {
        push_spellings(&mut expanded, root);
    }
    push_spellings(&mut expanded, &std::env::temp_dir());
    #[cfg(unix)]
    push_spellings(&mut expanded, Path::new("/tmp"));
    expanded
}

/// Escape one path into an SBPL string literal (backslash and double quote).
fn sbpl_escape(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// The Seatbelt profile (competitor-proven shape, context §7.5): allow
/// everything, deny all file writes, re-allow writes under each expanded
/// allow root, and keep /dev/null writable (ubiquitous `2>/dev/null`).
pub fn sbpl_profile(allow_roots: &[PathBuf]) -> String {
    let mut profile = String::from("(version 1)(allow default)(deny file-write*)");
    for root in expand_allow_roots(allow_roots) {
        profile.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))",
            sbpl_escape(&root)
        ));
    }
    profile.push_str("(allow file-write* (literal \"/dev/null\"))");
    profile
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Given a fence over one allow root, when the SBPL profile is built,
    /// then it carries the deny-all-writes baseline, the root's subpath
    /// allowance, the /dev/null literal allowance, and the version header.
    #[test]
    fn should_emit_deny_then_per_root_allows_when_building_the_profile() {
        let profile = sbpl_profile(&[PathBuf::from("/ws")]);
        assert!(profile.starts_with("(version 1)"));
        assert!(profile.contains("(allow default)"));
        assert!(profile.contains("(deny file-write*)"));
        assert!(profile.contains("(allow file-write* (subpath \"/ws\"))"));
        assert!(profile.contains("(allow file-write* (literal \"/dev/null\"))"));
    }

    /// Given a path containing SBPL string metacharacters, when it is put in
    /// an allow root, then the emitted literal escapes backslashes and
    /// double quotes.
    #[test]
    fn should_escape_metacharacters_when_building_the_profile() {
        let profile = sbpl_profile(&[PathBuf::from("/a\"b\\c")]);
        assert!(
            profile.contains("\\\"") && profile.contains("\\\\"),
            "profile: {profile}"
        );
    }

    /// Given raw allow roots, when expanded, then every root appears in its
    /// given spelling AND its canonical form, and the OS temp dir (both
    /// spellings) and unix /tmp join the list.
    #[test]
    fn should_expand_roots_with_aliases_and_temp_dirs_when_deriving() {
        let tmp = tempfile::tempdir().unwrap();
        let expanded = expand_allow_roots(&[tmp.path().to_path_buf()]);
        assert!(
            expanded.contains(&tmp.path().to_path_buf()),
            "lexical spelling kept: {expanded:?}"
        );
        assert!(
            expanded.contains(&tmp.path().canonicalize().unwrap()),
            "canonical spelling kept: {expanded:?}"
        );
        assert!(
            expanded.iter().any(|p| p == &std::env::temp_dir()),
            "OS temp dir allowed: {expanded:?}"
        );
        assert!(
            expanded
                .iter()
                .any(|p| p == std::path::Path::new("/tmp")),
            "the unix /tmp spelling allowed: {expanded:?}"
        );
    }

    /// Given duplicate roots differing only by spelling, when expanded,
    /// then the list is deduplicated.
    #[test]
    fn should_deduplicate_equivalent_roots_when_expanding() {
        let tmp = tempfile::tempdir().unwrap();
        let expanded =
            expand_allow_roots(&[tmp.path().to_path_buf(), tmp.path().canonicalize().unwrap()]);
        let lexical_count = expanded.iter().filter(|p| p == &tmp.path()).count();
        assert_eq!(lexical_count, 1);
    }

    /// Given the unix `/tmp` root, when the profile is expanded, then the
    /// symlink-free target (`/private/tmp` on macOS) is present — Seatbelt
    /// matches the resolved path, so allowing only the alias spelling would
    /// deny every `/tmp` write.
    #[test]
    #[cfg(unix)]
    fn should_include_the_symlink_target_when_expanding_an_aliased_root() {
        let expanded = expand_allow_roots(&[PathBuf::from("/tmp")]);
        let resolved = Path::new("/tmp").canonicalize().expect("/tmp must resolve");
        assert!(
            expanded.contains(&resolved),
            "the symlink target must be allowed: {expanded:?}"
        );
    }

    /// Given an existing root spelled with a trailing separator, when
    /// expanded, then the separator-free spelling is present too — the raw
    /// spelling must not shadow the form Seatbelt matches.
    #[test]
    fn should_normalize_trailing_separators_when_expanding() {
        let tmp = tempfile::tempdir().unwrap();
        let spelled = PathBuf::from(format!("{}/", tmp.path().to_string_lossy()));
        let expanded = expand_allow_roots(&[spelled]);
        assert!(
            expanded.contains(&tmp.path().to_path_buf()),
            "the separator-free spelling must be allowed: {expanded:?}"
        );
    }

    /// A scratch directory guaranteed OUTSIDE every allow root: under the
    /// crate's own `target/` dir. Never `tempfile::tempdir()` — the OS temp
    /// tree is an unconditional allow root, so a "tempfile outside" is in
    /// fact inside and its writes would be allowed. Caller-unique name.
    /// Only the macOS `integration_tests` consume it (the fence mechanism
    /// is macOS-only), so it compiles there alone — otherwise it is dead
    /// code on every other platform.
    #[cfg(target_os = "macos")]
    pub(super) fn outside_scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("test-fence-outside")
            .join(format!("{}-{}", name, std::process::id()));
        std::fs::create_dir_all(&dir).expect("create outside scratch dir");
        dir
    }

    /// Given an allow root, when the profile is built, then the filesystem
    /// root is never among the allowances — an allow of `/` would turn the
    /// deny-all-writes baseline into a no-op and silently disable the fence.
    #[test]
    fn should_never_allow_the_filesystem_root_when_building_the_profile() {
        let profile = sbpl_profile(&[PathBuf::from("/nonexistent-root/for-profile")]);
        assert!(
            !profile.contains("(subpath \"/\")"),
            "the root path must never be an allow root: {profile}"
        );
    }
}

/// Real-sandbox-exec integration tests (M0 gold ①③④ + probes). macOS only:
/// they require /usr/bin/sandbox-exec (present on macOS dev machines and the
/// macOS CI runners).
#[cfg(all(test, target_os = "macos"))]
mod integration_tests {
    use super::tests::outside_scratch_dir;
    use super::*;
    use crate::process::{ExecOptions, LocalProcess, OsProcess};
    use mirri_test_support::wait_for::wait_for_async;
    use std::time::Duration;

    /// Run `command` under `sh -c` with the fence over `roots`; return
    /// (exit_code, stdout, stderr).
    async fn run_fenced(command: &str, roots: &[PathBuf]) -> (i32, String, String) {
        let opts = ExecOptions {
            fence: Some(CommandFence {
                allow_roots: roots.to_vec(),
            }),
            ..ExecOptions::default()
        };
        let process = LocalProcess;
        let mut child = process
            .exec("sh", &["-c", command], &opts)
            .await
            .expect("spawn");
        let mut stdout = String::new();
        let mut stderr = String::new();
        if let Some(mut out) = child.take_stdout() {
            use tokio::io::AsyncReadExt;
            let _ = out.read_to_string(&mut stdout).await;
        }
        if let Some(mut err) = child.take_stderr() {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_string(&mut stderr).await;
        }
        let code = child.wait().await.expect("wait");
        (code, stdout, stderr)
    }

    /// Signal-0 existence probe for a process group — the same primitive the
    /// production group-kill path uses.
    fn group_exists(pgid: i32) -> bool {
        nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid), None).is_ok()
    }

    /// Upper bound on a group transition. It is a backstop, not a wait: the
    /// poll returns as soon as the condition holds.
    const GROUP_DEADLINE: Duration = Duration::from_secs(10);
    /// Polling step (helper-internal, per the test-hygiene contract).
    const POLL_STEP: Duration = Duration::from_millis(20);

    /// Poll until the fenced group has live members, then assert — a spawned
    /// group may still be starting the instant `exec` returns.
    async fn wait_until_group_exists(pgid: i32) {
        wait_for_async(GROUP_DEADLINE, POLL_STEP, || {
            group_exists(pgid).then_some(())
        })
        .await
        .unwrap_or_else(|err| panic!("the fenced group never started: {err}"));
    }

    /// Poll until every member of the fenced group is gone, then assert —
    /// the group must not outlive its kill.
    async fn wait_until_group_is_gone(pgid: i32) {
        wait_for_async(GROUP_DEADLINE, POLL_STEP, || {
            (!group_exists(pgid)).then_some(())
        })
        .await
        .unwrap_or_else(|err| panic!("the fenced process group must be reaped: {err}"));
    }

    /// Given a fenced run over a workspace root, when the command writes a
    /// file outside every allow root, then the write is denied and the file
    /// is not created — M0 gold ①. The outside fixture lives under the
    /// crate's `target/` dir, never a tempdir (the temp tree is an
    /// unconditional allow root).
    ///
    /// `sh` semantics on a failed redirection (verified on macOS): the shell
    /// reports the error, the enclosing `if` condition is false, and the
    /// script still exits 0 — so `DENIED` plus the file's absence is the
    /// observable, not the exit code.
    #[tokio::test]
    async fn should_deny_the_outside_write_when_fenced() {
        let ws = tempfile::tempdir().unwrap();
        let outside = outside_scratch_dir("deny-outside");
        let target = outside.join("f.txt");
        let _ = std::fs::remove_file(&target);
        let (code, stdout, stderr) = run_fenced(
            &format!("if echo x > {target:?}; then echo CREATED; else echo DENIED; fi"),
            &[ws.path().to_path_buf()],
        )
        .await;
        assert_eq!(code, 0, "sh swallows the failed redirection: {stderr}");
        assert!(
            stdout.contains("DENIED"),
            "stdout: {stdout} stderr: {stderr}"
        );
        assert!(!stdout.contains("CREATED"), "stdout: {stdout}");
        assert!(!target.exists(), "the outside file must not exist");
        assert!(
            stderr.contains("permitted"),
            "the denial must be observable on stderr: {stderr}"
        );
    }

    /// Given the same shape without an `if` guard, when the redirection is
    /// denied, then the command exits non-zero — the denial surfaces as an
    /// exit status when nothing swallows it.
    #[tokio::test]
    async fn should_exit_non_zero_when_the_unprotected_redirection_is_denied() {
        let ws = tempfile::tempdir().unwrap();
        let outside = outside_scratch_dir("deny-exit");
        let target = outside.join("f.txt");
        let _ = std::fs::remove_file(&target);
        let (code, _stdout, stderr) =
            run_fenced(&format!("echo x > {target:?}"), &[ws.path().to_path_buf()]).await;
        assert_ne!(code, 0, "stderr: {stderr}");
        assert!(!target.exists(), "the outside file must not exist");
    }

    /// Given a fenced run, when the command writes inside an allow root,
    /// then the write succeeds — M0 gold ② (os layer half).
    #[tokio::test]
    async fn should_allow_the_inside_write_when_fenced() {
        let ws = tempfile::tempdir().unwrap();
        let target = ws.path().join("ok.txt");
        let (code, stdout, stderr) = run_fenced(
            &format!("if echo x > {target:?}; then echo CREATED; else echo DENIED; fi"),
            &[ws.path().to_path_buf()],
        )
        .await;
        assert_eq!(code, 0, "stderr: {stderr}");
        assert!(
            stdout.contains("CREATED"),
            "stdout: {stdout} stderr: {stderr}"
        );
        assert!(target.exists());
    }

    /// Given a fenced run whose allow roots never mention the temp dir
    /// explicitly, when the command writes via the `/tmp` alias spelling and
    /// the OS temp dir, then both writes succeed — M0 gold ③ (alias forms:
    /// /tmp ↔ /private/tmp, /var/folders ↔ /private/var/folders).
    #[tokio::test]
    async fn should_allow_temp_alias_spellings_when_fenced() {
        let ws = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let slash_tmp_file = PathBuf::from(format!("/tmp/m0-fence-{pid}"));
        let os_tmp_file = std::env::temp_dir().join(format!("m0-fence-{pid}"));
        let (code, stdout, stderr) = run_fenced(
            &format!("echo a > {slash_tmp_file:?} && echo b > {os_tmp_file:?} && echo CREATED"),
            &[ws.path().to_path_buf()],
        )
        .await;
        assert_eq!(code, 0, "stdout: {stdout} stderr: {stderr}");
        assert!(
            stdout.contains("CREATED"),
            "stdout: {stdout} stderr: {stderr}"
        );
        assert!(slash_tmp_file.exists(), "the /tmp alias write must land");
        assert!(os_tmp_file.exists(), "the OS temp dir write must land");
        let _ = std::fs::remove_file(&slash_tmp_file);
        let _ = std::fs::remove_file(&os_tmp_file);
    }

    /// Given a fenced run, when the command redirects to /dev/null, then the
    /// command still succeeds (the profile's /dev/null allowance).
    #[tokio::test]
    async fn should_allow_dev_null_redirects_when_fenced() {
        let ws = tempfile::tempdir().unwrap();
        let (code, _stdout, stderr) = run_fenced(
            "echo hi > /dev/null 2>/dev/null",
            &[ws.path().to_path_buf()],
        )
        .await;
        assert_eq!(code, 0, "stderr: {stderr}");
    }

    /// Given a fenced run, when a grandchild process (background subshell)
    /// writes outside the allow roots, then the write is denied too —
    /// Seatbelt confinement inherits to all descendants (M0 gold ④
    /// transitivity half). The grandchild also writes a file INSIDE the
    /// workspace: its existence proves the grandchild actually ran (the
    /// outside miss is then confinement, not a no-op shell).
    #[tokio::test]
    async fn should_deny_the_grandchild_outside_write_when_fenced() {
        let ws = tempfile::tempdir().unwrap();
        let outside = outside_scratch_dir("grandchild-outside");
        let target = outside.join("g.txt");
        let inside_marker = ws.path().join("grandchild-ran.txt");
        let _ = std::fs::remove_file(&target);
        let (code, stdout, stderr) = run_fenced(
            &format!(
                "( echo x > {target:?}; echo y > {inside_marker:?} ) & wait; echo rc=$?"
            ),
            &[ws.path().to_path_buf()],
        )
        .await;
        assert_eq!(
            code, 0,
            "the parent completes; the grandchild write is what fails"
        );
        assert!(
            inside_marker.exists(),
            "the grandchild provably ran (its inside write landed): {stdout} {stderr}"
        );
        assert!(
            !target.exists(),
            "the grandchild's outside file must not exist: {stdout} {stderr}"
        );
    }

    /// Given a fenced long-running command, when the child is killed via the
    /// existing group-kill path, then the whole fenced group dies — kill
    /// semantics hold under the wrapper (sandbox-exec execs the target, so
    /// the pid we hold IS the shell and the pgid invariant survives; M0 gold
    /// ⑤ os-layer half).
    #[tokio::test]
    async fn should_group_kill_the_fenced_tree_when_killed() {
        let ws = tempfile::tempdir().unwrap();
        let opts = ExecOptions {
            fence: Some(CommandFence {
                allow_roots: vec![ws.path().to_path_buf()],
            }),
            ..ExecOptions::default()
        };
        let process = LocalProcess;
        let mut child = process
            .exec("sh", &["-c", "sleep 30 & wait"], &opts)
            .await
            .expect("spawn");
        let pid = child.pid() as i32;
        wait_until_group_exists(pid).await;
        child.kill().await.expect("kill");
        wait_until_group_is_gone(pid).await;
    }

    /// Given a fenced long-running command left as an orphan, when the
    /// orphan sweeper's syscall pair (SIGTERM → grace → SIGKILL on the pgid)
    /// runs, then the whole fenced group is gone — the pgid survived the
    /// sandbox-exec wrapper unchanged.
    #[tokio::test]
    async fn should_group_terminate_the_fenced_tree_when_orphaned() {
        let ws = tempfile::tempdir().unwrap();
        let opts = ExecOptions {
            fence: Some(CommandFence {
                allow_roots: vec![ws.path().to_path_buf()],
            }),
            ..ExecOptions::default()
        };
        let process = LocalProcess;
        let child = process
            .exec("sh", &["-c", "sleep 30 & wait"], &opts)
            .await
            .expect("spawn");
        let pid = child.pid() as i32;
        // Leak the handle: the test simulates an orphan whose supervisor is
        // gone, then sweeps by the bare pgid.
        std::mem::forget(child);
        wait_until_group_exists(pid).await;

        let nix_pgid = nix::unistd::Pid::from_raw(pid);
        let _ = nix::sys::signal::killpg(nix_pgid, nix::sys::signal::Signal::SIGTERM);
        // The SIGKILL escalation is what guarantees the group is gone
        // whether or not the shell honoured the SIGTERM grace window.
        let _ = wait_for_async(GROUP_DEADLINE, POLL_STEP, || {
            (!group_exists(pid)).then_some(())
        })
        .await;
        let _ = nix::sys::signal::killpg(nix_pgid, nix::sys::signal::Signal::SIGKILL);
        wait_until_group_is_gone(pid).await;
    }

    /// Given a fence, when the wrapper argv is built, then it is the
    /// sandbox-exec invocation carrying the profile and the
    /// `--`-separated original argv — the shape the pid/pgid identity
    /// relies on.
    #[test]
    fn should_build_the_sandbox_exec_invocation_when_wrapping_a_fenced_argv() {
        let fence = CommandFence {
            allow_roots: vec![PathBuf::from("/ws")],
        };
        let (cmd, args) =
            crate::process::wrap_fenced_argv("sh", &["-c", "echo hi"], &fence).expect("wrap");
        assert_eq!(cmd, "/usr/bin/sandbox-exec");
        assert_eq!(args[0], "-p");
        assert!(
            args[1].contains("(deny file-write*)"),
            "profile: {}",
            args[1]
        );
        assert_eq!(&args[2..], &["--", "sh", "-c", "echo hi"]);
    }

    /// M0 gold ⑦ (manual probe, #[ignore] so CI never flakes on timing):
    /// measure 50 fenced vs 50 unfenced spawns of `true` and print the
    /// medians. The stop-loss threshold is a 3× overhead (proposal §5 M0);
    /// a breach halts M1/M2 pending re-adjudication.
    #[tokio::test]
    #[ignore = "manual M0 overhead probe — run with --ignored and record the numbers"]
    async fn should_measure_fence_overhead_when_probed() {
        let ws = tempfile::tempdir().unwrap();
        let fenced_opts = ExecOptions {
            fence: Some(CommandFence {
                allow_roots: vec![ws.path().to_path_buf()],
            }),
            ..ExecOptions::default()
        };
        let plain_opts = ExecOptions::default();
        let run = |opts: ExecOptions| async move {
            let started = std::time::Instant::now();
            let process = LocalProcess;
            let mut child = process
                .exec("sh", &["-c", "true"], &opts)
                .await
                .expect("spawn");
            let _ = child.wait().await;
            started.elapsed()
        };
        let mut fenced = Vec::new();
        let mut plain = Vec::new();
        for _ in 0..50 {
            fenced.push(run(fenced_opts.clone()).await);
            plain.push(run(plain_opts.clone()).await);
        }
        fenced.sort();
        plain.sort();
        let median = |v: &[std::time::Duration]| v[v.len() / 2];
        println!(
            "fence overhead probe: fenced median {:?}, unfenced median {:?}, ratio {:.2}",
            median(&fenced),
            median(&plain),
            median(&fenced).as_secs_f64() / median(&plain).as_secs_f64()
        );
    }
}
