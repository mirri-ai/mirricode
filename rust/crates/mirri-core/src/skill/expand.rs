//! Skill body placeholder expansion (plan 07).

use std::path::Path;

/// Inputs for expanding a skill markdown body before injection.
#[derive(Debug, Clone)]
pub struct ExpandContext<'a> {
    pub args: &'a str,
    pub skill_dir: &'a Path,
    pub session_id: Option<&'a str>,
    /// Ordered names from frontmatter `arguments` (for `$name` placeholders).
    pub argument_names: &'a [String],
}

/// Expand placeholders in `body` per user-doc semantics (MIRRI_* primary).
pub fn expand_skill_body(body: &str, ctx: ExpandContext<'_>) -> String {
    let tokens = tokenize_args(ctx.args);
    let skill_dir = ctx.skill_dir.display().to_string();
    let session_id = ctx.session_id.unwrap_or("");

    let mut out = body.to_string();
    for (idx, token) in tokens.iter().enumerate() {
        let pos = format!("${idx}");
        if out.contains(&pos) {
            out = out.replace(&pos, token);
        }
        let bracket = format!("$ARGUMENTS[{idx}]");
        if out.contains(&bracket) {
            out = out.replace(&bracket, token);
        }
    }
    for (idx, name) in ctx.argument_names.iter().enumerate() {
        let key = format!("${name}");
        if out.contains(&key)
            && let Some(token) = tokens.get(idx)
        {
            out = out.replace(&key, token);
        }
    }
    if out.contains("$ARGUMENTS") {
        out = out.replace("$ARGUMENTS", ctx.args);
    }
    for (alias, value) in [
        ("${MIRRI_SKILL_DIR}", skill_dir.as_str()),
        ("${MIRRICODE_SKILL_DIR}", skill_dir.as_str()),
        ("${MIRRI_SESSION_ID}", session_id),
        ("${MIRRICODE_SESSION_ID}", session_id),
    ] {
        if out.contains(alias) {
            out = out.replace(alias, value);
        }
    }

    let had_placeholder = body.contains("$ARGUMENTS")
        || body.contains("${MIRRI_SKILL_DIR}")
        || body.contains("${MIRRICODE_SKILL_DIR}")
        || body.contains("${MIRRI_SESSION_ID}")
        || body.contains("${MIRRICODE_SESSION_ID}")
        || ctx.argument_names.iter().any(|n| body.contains(&format!("${n}")))
        || (0..tokens.len()).any(|i| {
            body.contains(&format!("${i}")) || body.contains(&format!("$ARGUMENTS[{i}]"))
        });

    if !ctx.args.is_empty() && !had_placeholder {
        out = format!("{out}\n\nARGUMENTS: {}", ctx.args);
    }
    out
}

/// Split an argument string on whitespace; single/double quotes group tokens.
pub fn tokenize_args(args: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = args.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let token = if c == '"' || c == '\'' {
            let quote = chars.next().unwrap();
            let mut s = String::new();
            for ch in chars.by_ref() {
                if ch == quote {
                    break;
                }
                s.push(ch);
            }
            s
        } else {
            let mut s = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() {
                    break;
                }
                s.push(chars.next().unwrap());
            }
            s
        };
        if !token.is_empty() {
            tokens.push(token);
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn should_expand_arguments_and_skill_dir_when_placeholders_present() {
        let body = "Review $ARGUMENTS in ${MIRRI_SKILL_DIR}";
        let expanded = expand_skill_body(
            body,
            ExpandContext {
                args: "fix login",
                skill_dir: Path::new("/home/skills/review-pr"),
                session_id: Some("sess-1"),
                argument_names: &[],
            },
        );
        assert!(expanded.contains("fix login"));
        assert!(expanded.contains("/home/skills/review-pr"));
    }

    #[test]
    fn should_append_arguments_line_when_body_has_no_placeholders() {
        let expanded = expand_skill_body(
            "Do the thing.",
            ExpandContext {
                args: "a b",
                skill_dir: Path::new("/x"),
                session_id: None,
                argument_names: &[],
            },
        );
        assert_eq!(expanded, "Do the thing.\n\nARGUMENTS: a b");
    }

    #[test]
    fn should_group_quoted_tokens_when_tokenizing_args() {
        assert_eq!(
            tokenize_args(r#"-m "fix bug" patch"#),
            vec!["-m".to_string(), "fix bug".to_string(), "patch".to_string()]
        );
    }
}