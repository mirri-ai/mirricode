//! MCP qualified tool names — must stay byte-identical to `mirri_mcp::naming`.
//!
//! Duplicated here so `mirri-core` does not depend on `mirri-mcp` (zero-io
//! gate: `mirri-mcp` pulls `reqwest`).

const MAX_TOOL_NAME_LENGTH: usize = 64;
const NAME_PREFIX: &str = "mcp__";

pub fn qualify_tool_name(server_name: &str, tool_name: &str) -> String {
    let sanitized_server = sanitize(server_name);
    let sanitized_tool = sanitize(tool_name);
    let server_part = if sanitized_server.is_empty() {
        "_"
    } else {
        &sanitized_server
    };
    let tool_part = if sanitized_tool.is_empty() {
        "_"
    } else {
        &sanitized_tool
    };
    let full = format!("{NAME_PREFIX}{server_part}__{tool_part}");
    if full.len() <= MAX_TOOL_NAME_LENGTH {
        return full;
    }
    truncate_with_hash(&full, MAX_TOOL_NAME_LENGTH)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn truncate_with_hash(name: &str, max_len: usize) -> String {
    let hash = fnv1a_hash(name);
    let suffix = format!("_{hash:08x}");
    let keep_len = max_len.saturating_sub(suffix.len());
    let truncated: String = name.chars().take(keep_len).collect();
    format!("{truncated}{suffix}")
}

fn fnv1a_hash(s: &str) -> u32 {
    const FNV_OFFSET_BASIS: u32 = 0x811c9dc5;
    const FNV_PRIME: u32 = 0x0100_0193;
    let mut hash = FNV_OFFSET_BASIS;
    for byte in s.bytes() {
        hash ^= byte as u32;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::qualify_tool_name;

    #[test]
    fn should_match_mirri_mcp_naming_for_simple_server_and_tool() {
        assert_eq!(
            qualify_tool_name("filesystem", "read_file"),
            "mcp__filesystem__read_file"
        );
        assert_eq!(
            qualify_tool_name("my-server", "jira_get_issue"),
            "mcp__my-server__jira_get_issue"
        );
    }
}
