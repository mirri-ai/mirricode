//! `CommandFencePolicy` — the single decision point for the command fence
//! (P-006 M1): the env/config gate, the auto-mode bypass signal, and the
//! allow-root set the OS fence confines writes to.
//!
//! The mechanism lives in `mirri_os::fence` (an [`ExecOptions::fence`]
//! confines a spawned command tree's writes); this module owns the *policy*:
//! which modes fence, whether the fence is on at all, and where the command
//! tree may write.
//!
//! [`ExecOptions::fence`]: mirri_os::ExecOptions::fence
//!
//! Decision order (one call = one run's fence decision):
//!
//! 1. **Gate** — `MIRRI_COMMAND_FENCE` is set → its value decides (`1` /
//!    `true` / `on` on, anything else off); unset → `[command-fence]
//!    enabled` decides. The env flag beats the config, so one process can be
//!    opted in without touching any config file.
//! 2. **Gate closed** → no fence, no bypass signal (the dark default).
//! 3. **Gate open + `Auto`** → no fence, `auto_bypassed = true` (the mode's
//!    adjudicated no-fence semantics, reported so the turn can record that
//!    the session ran unfenced).
//! 4. **Gate open + `Manual` / `Yolo`** → fenced over the workspace root,
//!    every granted additional dir, and the pre-authorized directory list
//!    (with `~` expanded against the OS home).
//!
//! [`CommandFenceInputs`] bundles the three live inputs (permission
//! manager, workspace sandbox, config section) and its
//! [`CommandFenceInputs::command_fence`] performs the delegation — the
//! foreground Bash, background Bash, PowerShell, and `!` faces all hold the
//! same bundle, so no face can drift onto a different decision.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::config::CommandFenceConfig;
use crate::permission::{PermissionManager, PermissionMode};
use crate::tools::WorkspacePaths;

/// The opt-in switch for the command fence. Read per decision; any value
/// other than `1` / `true` / `on` turns the fence off even when
/// `[command-fence] enabled` is set (the env flag wins whenever it exists).
const COMMAND_FENCE_ENV: &str = "MIRRI_COMMAND_FENCE";

/// The live inputs of the command-fence decision (P-006 M1) — one bundle
/// every command face holds (`BashTool`, `PowerShellTool`, the `!` runner's
/// caller) so all of them ask the same question of the same state.
///
/// Every field is read at call time, not at construction: the permission
/// mode switches at runtime (`agent.setPermission`), the workspace sandbox
/// gains directories at runtime (`addAdditionalDir`), and a config reload
/// can land a new `[command-fence]` section — the fence must follow all
/// three without rebuilding the face.
#[derive(Clone)]
pub struct CommandFenceInputs {
    /// The agent's permission manager — its mode picks the fence policy.
    pub permission_manager: Arc<PermissionManager>,
    /// The session sandbox — supplies the allow roots (root ∪ additional).
    pub workspace: Arc<WorkspacePaths>,
    /// The `[command-fence]` section; `None` means the section is absent and
    /// the resolver reads [`CommandFenceConfig::default`] (dark, ADR-002
    /// pre-authorized list).
    pub config: Option<Arc<CommandFenceConfig>>,
}

impl CommandFenceInputs {
    /// The fence decision for one command run — a delegation to
    /// [`CommandFencePolicy::resolve`], the single decision point every
    /// face shares (`~` expansion reads the OS home here).
    pub fn command_fence(&self) -> Resolution {
        CommandFencePolicy::resolve(
            &self.permission_manager.mode(),
            &self.workspace,
            self.config.as_deref().unwrap_or(&DEFAULT_CONFIG),
            &mirri_os::os_home_dir().unwrap_or_default(),
        )
    }

    /// The allow-root count the fence WOULD enforce for this session, or
    /// `None` while the gate is closed (no fence policy exists to report).
    ///
    /// The count is a property of the session (workspace ∪ additional ∪
    /// pre-authorized dirs), not of a run's mode — so an auto-mode bypass
    /// reports the roots it was admitted *past*. The admission start (the
    /// spawned turn task) stamps it onto the tool result's bypass note; see
    /// [`crate::turn_flow::command_fence_telemetry`].
    pub fn roots_len_when_fenced(&self) -> Option<usize> {
        let config = self.config.as_deref().unwrap_or(&DEFAULT_CONFIG);
        if !gate_open(config) {
            return None;
        }
        Some(
            allow_roots(
                &self.workspace,
                config,
                &mirri_os::os_home_dir().unwrap_or_default(),
            )
            .len(),
        )
    }
}

/// The config a fence decision reads when the `[command-fence]` section is
/// absent: the dark default with the ADR-002 pre-authorized list.
static DEFAULT_CONFIG: std::sync::LazyLock<CommandFenceConfig> =
    std::sync::LazyLock::new(CommandFenceConfig::default);

/// One run's fence decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// The fence to hand to the spawn, or `None` when the run is unfenced
    /// (the gate is closed, or the mode is `Auto`).
    pub fence: Option<mirri_os::fence::CommandFence>,
    /// `true` only when the gate is open AND the mode is `Auto`: the session
    /// ran with the fence enabled by configuration but without confinement.
    /// Always `false` when the gate is closed — a dark fence is not a bypass.
    pub auto_bypassed: bool,
}

/// The shared fence policy (P-006 M1) — a stateless resolver.
pub struct CommandFencePolicy;

impl CommandFencePolicy {
    /// Resolve the fence for one command run.
    ///
    /// `home` is the OS user home the `~`-rooted pre-authorized entries are
    /// expanded against (passed in so the decision is testable without the
    /// real home directory).
    pub fn resolve(
        mode: &PermissionMode,
        workspace: &WorkspacePaths,
        config: &CommandFenceConfig,
        home: &Path,
    ) -> Resolution {
        if !gate_open(config) {
            // Dark default: zero behavior change, and nothing to report.
            return Resolution {
                fence: None,
                auto_bypassed: false,
            };
        }
        match mode {
            PermissionMode::Auto => Resolution {
                fence: None,
                auto_bypassed: true,
            },
            PermissionMode::Manual | PermissionMode::Yolo => Resolution {
                fence: Some(mirri_os::fence::CommandFence {
                    allow_roots: allow_roots(workspace, config, home),
                }),
                auto_bypassed: false,
            },
        }
    }
}

/// Whether the fence is on: the env flag when it exists, else the config.
fn gate_open(config: &CommandFenceConfig) -> bool {
    match std::env::var(COMMAND_FENCE_ENV) {
        Ok(value) => matches!(value.as_str(), "1" | "true" | "on"),
        Err(_) => config.enabled,
    }
}

/// The allow roots of a fenced run: the workspace root, every granted
/// additional dir, then the configured pre-authorized dirs (in that order,
/// first spelling wins on duplicates).
///
/// A pre-authorized entry is skipped when it cannot be resolved to an
/// absolute path: `~`-rooted and absolute entries resolve, a relative entry
/// has no defined base and would silently allow the wrong directory.
fn allow_roots(workspace: &WorkspacePaths, config: &CommandFenceConfig, home: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::with_capacity(2 + config.preauthorized_dirs.len());
    roots.push(workspace.root().to_path_buf());
    roots.extend(workspace.additional());
    for entry in &config.preauthorized_dirs {
        if let Some(dir) = expand_preauthorized(entry, home)
            && !roots.contains(&dir)
        {
            roots.push(dir);
        }
    }
    roots
}

/// Expand one pre-authorized entry: `~`-rooted against `home` (the
/// `~`-expansion shape of `BashExecutionDirectoryAskPolicy::expand_home_rooted`
/// — bare `~` is the home itself), everything else kept as given. Non-empty
/// and absolute results only.
fn expand_preauthorized(entry: &str, home: &Path) -> Option<PathBuf> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    let expanded = match entry.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.strip_prefix('/').unwrap_or(rest))
        }
        // `~user/...` is another user's home — not ours to expand; a
        // non-absolute remainder keeps such an entry from resolving.
        _ => PathBuf::from(entry),
    };
    expanded.is_absolute().then_some(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default pre-authorized list — asserted by the policy tests below
    /// so a change to the ADR-002 seven is a deliberate edit of this list.
    const ADR_002_SEVEN: [&str; 7] = [
        "~/.m2",
        "~/.gradle",
        "~/.sdkman",
        "~/.npm",
        "~/.cache",
        "~/.cargo",
        "~/Library/Caches",
    ];

    /// A stubbed home so `~` expansion is assertable without the real one.
    fn fake_home() -> PathBuf {
        PathBuf::from("/stub/home")
    }

    fn workspace_at(root: &Path) -> WorkspacePaths {
        WorkspacePaths::new(root.to_path_buf())
    }

    /// A config with the ADR-002 defaults and the gate in the given state.
    fn config_with(enabled: bool) -> CommandFenceConfig {
        CommandFenceConfig {
            enabled,
            ..CommandFenceConfig::default()
        }
    }

    /// The fence's allow roots, or a panic when the resolution is unfenced.
    fn fenced_roots(resolution: &Resolution) -> Vec<PathBuf> {
        resolution
            .fence
            .as_ref()
            .unwrap_or_else(|| panic!("expected a fenced resolution, got {resolution:?}"))
            .allow_roots
            .clone()
    }

    /// Given the fence flag off and `[command-fence] enabled = false`, when
    /// the policy resolves a manual-mode run, then the run is unfenced and
    /// is not reported as an auto bypass (the dark default).
    #[test]
    fn should_resolve_unfenced_without_bypass_when_config_and_env_are_off() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.remove(COMMAND_FENCE_ENV);

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Manual,
            &workspace_at(&fake_home()),
            &config_with(false),
            &fake_home(),
        );

        // Then
        assert_eq!(
            resolution,
            Resolution {
                fence: None,
                auto_bypassed: false,
            }
        );
    }

    /// Given `MIRRI_COMMAND_FENCE=1` and the config off, when the policy
    /// resolves a manual-mode run, then the run is fenced — the env flag
    /// alone opts the process in.
    #[test]
    fn should_fence_when_the_env_flag_is_on_and_the_config_is_off() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let home = fake_home();

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Manual,
            &workspace_at(&home.join("ws")),
            &config_with(false),
            &home,
        );

        // Then
        assert!(resolution.fence.is_some(), "the env flag must fence");
        assert!(!resolution.auto_bypassed);
    }

    /// Given no env flag and `[command-fence] enabled = true`, when the
    /// policy resolves a yolo-mode run, then the run is fenced — the config
    /// alone turns the fence on.
    #[test]
    fn should_fence_when_the_config_is_on_and_the_env_flag_is_absent() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.remove(COMMAND_FENCE_ENV);
        let home = fake_home();

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Yolo,
            &workspace_at(&home.join("ws")),
            &config_with(true),
            &home,
        );

        // Then
        assert!(resolution.fence.is_some(), "the config must fence");
        assert!(!resolution.auto_bypassed);
    }

    /// Given `MIRRI_COMMAND_FENCE=0` and `[command-fence] enabled = true`,
    /// when the policy resolves a manual-mode run, then the run is unfenced
    /// and not a bypass — the env flag beats the config in both directions.
    #[test]
    fn should_resolve_unfenced_when_the_env_flag_is_off_and_the_config_is_on() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "0");

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Manual,
            &workspace_at(&fake_home()),
            &config_with(true),
            &fake_home(),
        );

        // Then
        assert_eq!(
            resolution,
            Resolution {
                fence: None,
                auto_bypassed: false,
            }
        );
    }

    /// Given an auto-mode session with the gate open, when the policy
    /// resolves the run, then it is unfenced and reported as an auto
    /// bypass — auto is the adjudicated no-fence mode, and the bypass signal
    /// exists so the run can be recorded.
    #[test]
    fn should_report_auto_bypass_without_fence_when_auto_and_the_gate_is_open() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "on");

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Auto,
            &workspace_at(&fake_home()),
            &config_with(true),
            &fake_home(),
        );

        // Then
        assert_eq!(
            resolution,
            Resolution {
                fence: None,
                auto_bypassed: true,
            }
        );
    }

    /// Given an auto-mode session with the gate closed, when the policy
    /// resolves the run, then nothing is reported — a dark fence has nothing
    /// to bypass.
    #[test]
    fn should_not_report_auto_bypass_when_auto_and_the_gate_is_closed() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.remove(COMMAND_FENCE_ENV);

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Auto,
            &workspace_at(&fake_home()),
            &config_with(false),
            &fake_home(),
        );

        // Then
        assert!(!resolution.auto_bypassed);
        assert!(resolution.fence.is_none());
    }

    /// Given a session with the gate open, a granted additional dir and the
    /// default pre-authorized list, when the fence inputs report the root
    /// count, then it matches the fenced resolution's roots — the telemetry
    /// reports the decision's roots, not a second opinion.
    #[test]
    fn should_report_the_fenced_root_count_when_the_gate_is_open() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let workspace = WorkspacePaths::new(fake_home().join("ws"));
        workspace.add_additional(fake_home().join("granted"));
        let inputs = CommandFenceInputs {
            permission_manager: Arc::new(PermissionManager::new(PermissionMode::Auto, vec![])),
            workspace: Arc::new(workspace),
            config: Some(Arc::new(config_with(true))),
        };

        // When
        let roots_len = inputs.roots_len_when_fenced();

        // Then
        assert_eq!(
            roots_len,
            Some(2 + ADR_002_SEVEN.len()),
            "root + additional + the seven pre-authorized dirs"
        );
    }

    /// Given a dark session (gate closed), when the fence inputs report the
    /// root count, then they report nothing — there is no fence policy to
    /// describe.
    #[test]
    fn should_report_no_root_count_when_the_gate_is_closed() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.remove(COMMAND_FENCE_ENV);
        let inputs = CommandFenceInputs {
            permission_manager: Arc::new(PermissionManager::new(PermissionMode::Auto, vec![])),
            workspace: Arc::new(WorkspacePaths::new(fake_home().join("ws"))),
            config: None,
        };

        // When / Then
        assert_eq!(inputs.roots_len_when_fenced(), None);
    }

    /// Given a yolo session with the gate open, a granted additional dir,
    /// and the default pre-authorized list, when the policy resolves the
    /// run, then the fence's roots are the workspace root, the additional
    /// dir, and the seven pre-authorized dirs expanded against the home.
    #[test]
    fn should_fence_over_root_additional_and_expanded_preauthorized_when_yolo_and_the_gate_is_open()
    {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let home = fake_home();
        let root = home.join("workspace");
        let additional = home.join("granted");
        let workspace = workspace_at(&root);
        workspace.add_additional(additional.clone());

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Yolo,
            &workspace,
            &config_with(true),
            &home,
        );

        // Then
        let mut expected = vec![root, additional];
        expected.extend(ADR_002_SEVEN.iter().map(|entry| {
            home.join(entry.strip_prefix("~/").expect("entries are ~-rooted"))
        }));
        assert_eq!(fenced_roots(&resolution), expected);
    }

    /// Given a pre-authorized entry spelled `~` and a bare-`~` entry, when
    /// the policy expands them, then the bare `~` is the home itself and
    /// both resolve against the injected home — not the real one.
    #[test]
    fn should_expand_home_rooted_preauthorized_entries_against_the_injected_home() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let home = fake_home();
        let config = CommandFenceConfig {
            enabled: true,
            preauthorized_dirs: vec!["~".to_string(), "~/.local/share/tool".to_string()],
        };

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Manual,
            &workspace_at(&home.join("ws")),
            &config,
            &home,
        );

        // Then
        let roots = fenced_roots(&resolution);
        assert!(roots.contains(&home), "bare ~ is the home: {roots:?}");
        assert!(
            roots.contains(&home.join(".local/share/tool")),
            "the ~-rooted entry expands under the home: {roots:?}"
        );
    }

    /// Given a pre-authorized entry equal to the workspace root and another
    /// equal to a granted additional dir, when the policy resolves the run,
    /// then each appears once — the roots are deduplicated.
    #[test]
    fn should_dedup_preauthorized_entries_against_the_workspace_roots() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let home = fake_home();
        let root = home.join("workspace");
        let additional = home.join("granted");
        let workspace = workspace_at(&root);
        workspace.add_additional(additional.clone());
        let config = CommandFenceConfig {
            enabled: true,
            preauthorized_dirs: vec![
                "~/.m2".to_string(),
                "~/.m2".to_string(),
                "~/workspace".to_string(),
                "~/granted".to_string(),
            ],
        };

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Yolo,
            &workspace,
            &config,
            &home,
        );

        // Then
        let roots = fenced_roots(&resolution);
        assert_eq!(
            roots,
            vec![root, additional, home.join(".m2")],
            "workspace-root and additional duplicates must collapse"
        );
    }

    /// Given a pre-authorized list holding a relative and an empty entry,
    /// when the policy resolves the run, then both are skipped — neither has
    /// an absolute base to allow.
    #[test]
    fn should_skip_relative_and_empty_preauthorized_entries() {
        // Given
        let mut env = mirri_test_support::env::EnvGuard::new();
        env.set(COMMAND_FENCE_ENV, "1");
        let home = fake_home();
        let config = CommandFenceConfig {
            enabled: true,
            preauthorized_dirs: vec!["relative/dir".to_string(), String::new(), "  ".to_string()],
        };

        // When
        let resolution = CommandFencePolicy::resolve(
            &PermissionMode::Manual,
            &workspace_at(&home.join("ws")),
            &config,
            &home,
        );

        // Then
        assert_eq!(fenced_roots(&resolution), vec![home.join("ws")]);
    }
}

#[cfg(test)]
mod config_tests {
    use crate::config::CommandFenceConfig;

    /// Given no `[command-fence]` section, when the typed config
    /// deserializes, then it is off with the ADR-002 seven pre-authorized —
    /// the dark default.
    #[test]
    fn should_default_to_disabled_with_the_adr_002_preauthorized_dirs() {
        // Given / When
        let config: CommandFenceConfig = toml::from_str("").expect("empty section parses");

        // Then
        assert!(!config.enabled, "the fence is off by default");
        assert_eq!(
            config.preauthorized_dirs,
            vec![
                "~/.m2".to_string(),
                "~/.gradle".to_string(),
                "~/.sdkman".to_string(),
                "~/.npm".to_string(),
                "~/.cache".to_string(),
                "~/.cargo".to_string(),
                "~/Library/Caches".to_string(),
            ]
        );
    }

    /// Given the section written in the file's field spelling, when it
    /// deserializes, then both keys land — the native spelling.
    #[test]
    fn should_parse_snake_case_keys_when_the_section_is_typed() {
        // Given / When
        let config: CommandFenceConfig =
            toml::from_str("enabled = true\npreauthorized_dirs = [\"/opt/tool\"]\n")
                .expect("snake_case keys parse");

        // Then
        assert!(config.enabled);
        assert_eq!(config.preauthorized_dirs, vec!["/opt/tool".to_string()]);
    }

    /// Given the section in the camelCase wire spelling of both fields, when
    /// it deserializes, then the camelCase keys are accepted alongside the
    /// native spelling — the TS-shape tolerance every typed section carries.
    #[test]
    fn should_parse_the_camel_case_field_spelling_when_the_section_is_typed() {
        // Given / When
        let config: CommandFenceConfig = toml::from_str(
            "enabled = true\npreauthorizedDirs = [\"/opt/tool\"]\n",
        )
        .expect("camelCase keys parse");

        // Then
        assert!(config.enabled);
        assert_eq!(config.preauthorized_dirs, vec!["/opt/tool".to_string()]);
    }
}
