//! Mount a disk-backed skill package directory into the session sandbox.

use std::sync::Arc;

use crate::tools::WorkspacePaths;

use super::{SkillDef, SkillSource};

/// Add the skill's package directory to the session sandbox so file tools
/// can read `references/` and siblings without per-file outside approval.
/// Builtin skills (`builtin://`) are no-ops.
pub fn mount_skill_package_dir(paths: Option<&Arc<WorkspacePaths>>, skill: &SkillDef) {
    let Some(paths) = paths else {
        return;
    };
    if skill.source == SkillSource::Builtin {
        return;
    }
    paths.add_additional(skill.path.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn should_add_skill_path_to_additional_dirs_when_mounting_disk_skill() {
        let workspace = TempDir::new().unwrap();
        let paths = Arc::new(crate::tools::WorkspacePaths::new(
            workspace.path().to_path_buf(),
        ));
        let skill_dir = workspace.path().join("skills").join("demo");
        let skill = SkillDef {
            name: "demo".into(),
            description: String::new(),
            path: skill_dir.clone(),
            source: SkillSource::Project,
            plugin: None,
            disable_model_invocation: false,
            is_sub_skill: false,
            argument_names: Vec::new(),
        };

        mount_skill_package_dir(Some(&paths), &skill);

        assert!(
            paths.additional().iter().any(|p| p == &skill_dir),
            "skill package dir must be mounted"
        );
    }

    #[test]
    fn should_not_mount_when_skill_is_builtin() {
        let workspace = TempDir::new().unwrap();
        let paths = Arc::new(crate::tools::WorkspacePaths::new(
            workspace.path().to_path_buf(),
        ));
        let skill = SkillDef {
            name: "write-goal".into(),
            description: String::new(),
            path: PathBuf::from("builtin://write-goal"),
            source: SkillSource::Builtin,
            plugin: None,
            disable_model_invocation: false,
            is_sub_skill: false,
            argument_names: Vec::new(),
        };

        mount_skill_package_dir(Some(&paths), &skill);

        assert!(paths.additional().is_empty());
    }
}