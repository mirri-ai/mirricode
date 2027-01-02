//! Mirri context-injection markup for skills (plan 07 / SDR-012).
//!
//! Write paths emit `mirri-*` tags. Read/match paths accept legacy `kimi-*`
//! for wire replay and older sessions.

/// Opening tag name written to model context (no angle brackets).
pub const SKILL_LOADED_TAG: &str = "mirri-skill-loaded";
/// Legacy tag still recognized when scanning conversation text.
pub const LEGACY_SKILL_LOADED_TAG: &str = "kimi-skill-loaded";

pub const PLUGIN_INSTRUCTIONS_TAG: &str = "mirri-plugin-instructions";
pub const LEGACY_PLUGIN_INSTRUCTIONS_TAG: &str = "kimi-plugin-instructions";

/// `Skill` tool description fragment: dedup rule referencing the loaded block.
pub fn skill_tool_dedup_phrase() -> &'static str {
    "if a <mirri-skill-loaded> block for it with the same args is already present in the conversation, follow those instructions directly instead of calling the tool again. Do call the tool again when you need the skill with different arguments — the loaded block was expanded with the earlier args and will not reflect new inputs."
}

/// Whether `text` contains a skill-loaded block for `name` (either mirri or kimi).
pub fn conversation_has_skill_loaded(name: &str, text: &str) -> bool {
    let escaped = super::escape_xml_attr(name);
    for tag in [SKILL_LOADED_TAG, LEGACY_SKILL_LOADED_TAG] {
        if text.contains(&format!("<{tag} name=\"{escaped}\""))
            || text.contains(&format!("<{tag} "))
                && text.contains(&format!("name=\"{escaped}\""))
        {
            return true;
        }
    }
    false
}

pub fn format_plugin_instructions(plugin_id: &str, instructions: &str) -> String {
    format!(
        "<{PLUGIN_INSTRUCTIONS_TAG} plugin=\"{}\">\n{instructions}\n</{PLUGIN_INSTRUCTIONS_TAG}>\n\n",
        super::escape_xml_attr(plugin_id)
    )
}

/// User-slash / user-inline activation wrap (attributes + expanded body).
pub fn format_user_skill_loaded(
    name: &str,
    trigger: &str,
    source: &str,
    dir: &str,
    args: Option<&str>,
    body: &str,
) -> String {
    let args_attr = super::escape_xml_attr(args.unwrap_or(""));
    format!(
        "<{SKILL_LOADED_TAG} name=\"{}\" trigger=\"{}\" source=\"{}\" dir=\"{}\" args=\"{}\">\n{body}\n</{SKILL_LOADED_TAG}>",
        super::escape_xml_attr(name),
        super::escape_xml_attr(trigger),
        super::escape_xml_attr(source),
        super::escape_xml_attr(dir),
        args_attr,
    )
}

/// Model-tool injection wrap (minimal attributes).
pub fn format_model_skill_loaded_injection(body: &str, args: Option<&str>) -> String {
    match args.filter(|a| !a.is_empty()) {
        Some(args) => format!(
            "<{SKILL_LOADED_TAG} args=\"{}\">\n{body}\n</{SKILL_LOADED_TAG}>",
            super::escape_xml_attr(args)
        ),
        None => format!("<{SKILL_LOADED_TAG}>\n{body}\n</{SKILL_LOADED_TAG}>"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_recognize_legacy_and_mirri_skill_loaded_blocks_for_dedup() {
        let mirri = format_user_skill_loaded(
            "commit",
            "user-slash",
            "project",
            "/p/.agents/skills/commit",
            Some("fix"),
            "body",
        );
        assert!(conversation_has_skill_loaded("commit", &mirri));
        let legacy = mirri.replace(SKILL_LOADED_TAG, LEGACY_SKILL_LOADED_TAG);
        assert!(conversation_has_skill_loaded("commit", &legacy));
        assert!(!conversation_has_skill_loaded("other", &mirri));
    }
}