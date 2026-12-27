//! Machine-readable footers for Read/Edit tool results (`<<<read_meta>>>` / `<<<edit_meta>>>`).

use serde_json::{json, Value};

pub const READ_META_START: &str = "<<<read_meta>>>";
pub const READ_META_END: &str = "<<<end>>>";
pub const EDIT_META_START: &str = "<<<edit_meta>>>";
pub const EDIT_META_END: &str = "<<<end>>>";
pub const WRITE_META_START: &str = "<<<write_meta>>>";
pub const WRITE_META_END: &str = "<<<end>>>";

/// Canonical compact JSON inside delimiter blocks (stable byte size).
fn meta_json_string(meta: &Value) -> String {
    serde_json::to_string(meta).unwrap_or_else(|_| "{}".to_string())
}

/// Full delimiter block bytes (start line, JSON, end line, trailing newline).
pub fn render_meta_block(start: &str, end: &str, meta: &Value) -> String {
    let mut block = String::new();
    block.push_str(start);
    block.push('\n');
    block.push_str(&meta_json_string(meta));
    block.push('\n');
    block.push_str(end);
    block.push('\n');
    block
}

pub fn read_meta_block_len(meta: &Value) -> usize {
    render_meta_block(READ_META_START, READ_META_END, meta).len()
}

pub fn edit_meta_block_len(meta: &Value) -> usize {
    render_meta_block(EDIT_META_START, EDIT_META_END, meta).len()
}

/// Split trailing read meta block from tool output, if present.
pub fn split_read_meta_suffix(text: &str) -> (String, Option<String>) {
    split_meta_suffix(text, READ_META_START)
}

/// Split trailing edit meta block from tool output, if present.
pub fn split_edit_meta_suffix(text: &str) -> (String, Option<String>) {
    split_meta_suffix(text, EDIT_META_START)
}

/// Split trailing write meta block from tool output, if present.
pub fn split_write_meta_suffix(text: &str) -> (String, Option<String>) {
    split_meta_suffix(text, WRITE_META_START)
}

fn split_meta_suffix(text: &str, start_marker: &str) -> (String, Option<String>) {
    let Some(idx) = text.find(start_marker) else {
        return (text.to_string(), None);
    };
    (
        text[..idx].to_string(),
        Some(text[idx..].to_string()),
    )
}

/// Truncate `output` so `output.len() + meta_block.len() <= max_total`, then append the block.
pub fn append_read_meta_capped(output: &mut String, meta: &Value, max_total: usize) {
    let block = render_meta_block(READ_META_START, READ_META_END, meta);
    append_block_capped(output, &block, max_total);
}

pub fn append_edit_meta_capped(output: &mut String, meta: &Value, max_total: usize) {
    let block = render_meta_block(EDIT_META_START, EDIT_META_END, meta);
    append_block_capped(output, &block, max_total);
}

pub fn append_write_meta_capped(output: &mut String, meta: &Value, max_total: usize) {
    let block = render_meta_block(WRITE_META_START, WRITE_META_END, meta);
    append_block_capped(output, &block, max_total);
}

fn append_block_capped(output: &mut String, block: &str, max_total: usize) {
    let max_body = max_total.saturating_sub(block.len());
    if output.len() > max_body {
        truncate_utf8_prefix(output, max_body);
    }
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(block);
}

/// Keep the first `max_bytes` UTF-8 bytes without splitting a codepoint.
pub(crate) fn truncate_utf8_prefix(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

/// Append a meta block after the human-visible body (no byte cap).
pub fn append_meta_block(output: &mut String, start: &str, end: &str, meta: &Value) {
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    output.push_str(&render_meta_block(start, end, meta));
}

pub fn append_read_meta(output: &mut String, meta: &Value) {
    append_meta_block(output, READ_META_START, READ_META_END, meta);
}

pub fn append_edit_meta(output: &mut String, meta: &Value) {
    append_meta_block(output, EDIT_META_START, EDIT_META_END, meta);
}

pub fn append_write_meta(output: &mut String, meta: &Value) {
    append_meta_block(output, WRITE_META_START, WRITE_META_END, meta);
}

/// Build one `items[]` entry for a successful ranged read.
#[allow(clippy::too_many_arguments)]
pub fn read_item_meta(
    path: &str,
    revision: &str,
    from_line: i64,
    to_line: u64,
    total_lines: usize,
    complete: bool,
    next_from_line: Option<u64>,
) -> Value {
    json!({
        "path": path,
        "revision": revision,
        "from_line": from_line,
        "to_line": to_line,
        "total_lines": total_lines,
        "complete": complete,
        "next_from_line": next_from_line,
    })
}

pub fn read_batch_meta(items: Vec<Value>, batch_complete: bool, pending_from_index: Option<usize>) -> Value {
    json!({
        "items": items,
        "batch_complete": batch_complete,
        "pending_from_index": pending_from_index,
    })
}

pub fn edit_success_meta(path: &str, revision: &str, hunks_applied: usize) -> Value {
    json!({
        "path": path,
        "revision": revision,
        "hunks_applied": hunks_applied,
    })
}

pub fn write_success_meta(path: &str, revision: Option<&str>, bytes_written: usize) -> Value {
    json!({
        "path": path,
        "revision": revision,
        "bytes_written": bytes_written,
    })
}

#[cfg(test)]
mod tests {
    // layer: T0
    use super::*;

    #[test]
    fn should_wrap_read_meta_with_fixed_delimiters() {
        let mut out = String::from("body");
        append_read_meta(&mut out, &json!({"items": []}));
        assert!(out.contains(READ_META_START));
        assert!(out.contains(READ_META_END));
        let json_start = out.find(READ_META_START).unwrap() + READ_META_START.len() + 1;
        let json_end = out.find(READ_META_END).unwrap();
        assert!(!out[json_start..json_end].contains("\n  "));
    }

    #[test]
    fn should_keep_read_meta_when_output_is_capped_to_max_total() {
        let body = "x".repeat(49_900);
        let meta = read_batch_meta(vec![], false, Some(1));
        let mut out = body;
        append_read_meta_capped(&mut out, &meta, 50_000);
        assert!(out.len() <= 50_000);
        assert!(out.ends_with("<<<end>>>\n") || out.contains(READ_META_END));
        assert!(out.contains(READ_META_START));
    }

    #[test]
    fn should_split_read_meta_suffix_from_tool_output() {
        let mut full = String::from("numbered lines\n");
        append_read_meta(&mut full, &json!({"items": [], "batch_complete": true}));
        let (body, suffix) = split_read_meta_suffix(&full);
        assert_eq!(body, "numbered lines\n");
        let suffix = suffix.expect("read meta suffix");
        assert!(suffix.starts_with(READ_META_START));
    }

    #[test]
    fn should_wrap_and_split_write_meta_with_fixed_delimiters() {
        let mut out = String::from("Wrote 6 bytes to /tmp/a.txt");
        let meta = write_success_meta("/tmp/a.txt", Some("abc123"), 6);
        append_write_meta_capped(&mut out, &meta, 50_000);
        assert!(out.contains(WRITE_META_START));
        assert!(out.contains(WRITE_META_END));
        let (body, suffix) = split_write_meta_suffix(&out);
        assert_eq!(body, "Wrote 6 bytes to /tmp/a.txt\n");
        let suffix = suffix.expect("write meta suffix");
        assert!(suffix.starts_with(WRITE_META_START));
        assert!(suffix.contains("\"revision\":\"abc123\""));
        assert!(suffix.contains("\"bytes_written\":6"));
    }
}