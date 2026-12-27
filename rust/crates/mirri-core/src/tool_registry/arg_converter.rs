//! Pre-validation argument conversion.
//!
//! Two converters (matching TypeScript):
//! 1. `parameter_alias_convert` — remaps LLM-hallucinated parameter names
//!    to canonical schema names (e.g. `offset` → `line_offset`)
//! 2. `numeric_string_convert` — coerces numeric strings to numbers where
//!    the schema declares `type: "number"`
//!
//! These run after parsing but before schema validation, to handle common
//! LLM argument mistakes gracefully.

use std::collections::HashSet;

use serde_json::Value;

/// Convert tool arguments before validation.
///
/// Applies both the parameter alias remapper and the numeric string coercer
/// in sequence.
pub fn convert_tool_args(tool_name: &str, schema: &Value, args: &mut Value) {
    if tool_name == "Read" {
        hoist_read_args_to_reads(args, schema);
    } else if tool_name == "Edit" {
        hoist_edit_args_to_changes(args, schema);
    } else if tool_name == "Write" {
        hoist_write_args(args, schema);
    }
    parameter_alias_convert(schema, args);
    numeric_string_convert(schema, args);
}

fn schema_has_property(schema: &Value, name: &str) -> bool {
    schema
        .get("properties")
        .and_then(|p| p.as_object())
        .is_some_and(|p| p.contains_key(name))
}

/// Legacy `path` / `files` → canonical `reads[]` before schema validation.
fn hoist_read_args_to_reads(args: &mut Value, schema: &Value) {
    if !schema_has_property(schema, "reads") {
        return;
    }
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if obj.contains_key("reads") {
        return;
    }
    if let Some(files) = obj.remove("files") {
        obj.insert("reads".to_string(), files);
        return;
    }
    let Some(path) = obj.remove("path") else {
        return;
    };
    let from_line = obj
        .remove("from_line")
        .or_else(|| obj.remove("line_offset"))
        .or_else(|| obj.remove("offset"));
    let max_lines = obj
        .remove("max_lines")
        .or_else(|| obj.remove("n_lines"));
    let mut entry = serde_json::json!({ "path": path });
    if let Some(v) = from_line {
        entry["from_line"] = v;
    }
    if let Some(v) = max_lines {
        entry["max_lines"] = v;
    }
    obj.insert("reads".to_string(), serde_json::json!([entry]));
}

/// Legacy single-hunk / `edits` → canonical `changes[]`; `expected_revision` → `revision`.
fn hoist_edit_args_to_changes(args: &mut Value, schema: &Value) {
    if !schema_has_property(schema, "changes") {
        return;
    }
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if let Some(rev) = obj.remove("expected_revision") {
        obj.entry("revision".to_string()).or_insert(rev);
    }
    if obj.contains_key("changes") {
        return;
    }
    if let Some(edits) = obj.remove("edits") {
        obj.insert("changes".to_string(), remap_edits_to_changes(edits));
        return;
    }
    let has_old = obj.contains_key("old_string");
    let has_new = obj.contains_key("new_string");
    if has_old ^ has_new {
        return;
    }
    let (Some(old), Some(new)) = (obj.remove("old_string"), obj.remove("new_string")) else {
        return;
    };
    let replace_all = obj.remove("replace_all").unwrap_or(Value::Bool(false));
    obj.insert(
        "changes".to_string(),
        serde_json::json!([{
            "old": old,
            "new": new,
            "all": replace_all
        }]),
    );
}

fn remap_edits_to_changes(edits: Value) -> Value {
    let Some(arr) = edits.as_array() else {
        return edits;
    };
    Value::Array(
        arr.iter()
            .map(|item| {
                serde_json::json!({
                    "old": item.get("old_string").or_else(|| item.get("old")),
                    "new": item.get("new_string").or_else(|| item.get("new")),
                    "all": item.get("replace_all").or_else(|| item.get("all")).unwrap_or(&Value::Bool(false))
                })
            })
            .collect(),
    )
}

/// Legacy `expected_revision` → canonical `revision` for Write.
fn hoist_write_args(args: &mut Value, schema: &Value) {
    if !schema_has_property(schema, "revision") {
        return;
    }
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if let Some(rev) = obj.remove("expected_revision") {
        obj.entry("revision".to_string()).or_insert(rev);
    }
}

/// Known parameter aliases (matching TypeScript `parameter-alias-config.ts`).
///
/// Each tuple is `(alias, canonical)`. When the args contain `alias` but NOT
/// `canonical`, and the schema has `canonical` in its properties, the alias
/// key is remapped to the canonical key.
const PARAMETER_ALIASES: &[(&str, &str)] = &[
    ("offset", "line_offset"),
    ("limit", "n_lines"),
    ("pattern", "regex"),
    ("path", "glob"),
    ("query", "pattern"),
];

/// Remap alias parameter names to canonical schema names.
///
/// If a key in `args` is NOT in `schema.properties`, but a known alias IS
/// listed in [`PARAMETER_ALIASES`], the alias key is remapped to the canonical
/// key. If both alias and canonical are present, the canonical value wins
/// (alias is dropped).
fn parameter_alias_convert(schema: &Value, args: &mut Value) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return;
    };

    let schema_keys: HashSet<&str> = props.keys().map(|s| s.as_str()).collect();

    for &(alias, canonical) in PARAMETER_ALIASES {
        // Only remap if the schema has the canonical key but NOT the alias key.
        if schema_keys.contains(canonical)
            && !schema_keys.contains(alias)
            && let Some(val) = obj.remove(alias)
        {
            // Canonical wins if already present (don't overwrite)
            obj.entry(canonical.to_string()).or_insert(val);
        }
    }
}

/// Coerce numeric strings to numbers where schema declares `type: "number"`.
///
/// This handles the common LLM mistake of passing `"42"` instead of `42` for
/// a numeric field. Only coerces when:
/// - The property schema exists and has `"type": "number"`
/// - The argument value is a string
/// - The string parses as `f64`
fn numeric_string_convert(schema: &Value, args: &mut Value) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    let Some(props) = schema.get("properties").and_then(|p| p.as_object()) else {
        return;
    };

    for (key, val) in obj.iter_mut() {
        if let Some(prop_schema) = props.get(key)
            && let Some(prop_type) = prop_schema.get("type").and_then(|t| t.as_str())
            && (prop_type == "number" || prop_type == "integer")
            && let Some(s) = val.as_str()
        {
            if prop_type == "number" {
                if let Ok(n) = s.parse::<f64>() {
                    *val = serde_json::json!(n);
                }
            } else if prop_type == "integer"
                && let Ok(n) = s.parse::<i64>()
            {
                *val = serde_json::json!(n);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_remap_alias_to_canonical_when_schema_has_canonical_key() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "line_offset": { "type": "number" }
            }
        });
        let mut args = serde_json::json!({"offset": 10});
        parameter_alias_convert(&schema, &mut args);
        assert_eq!(args["line_offset"], 10);
        assert!(args.get("offset").is_none());
    }

    #[test]
    fn should_keep_canonical_value_when_both_alias_and_canonical_present() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "line_offset": { "type": "number" }
            }
        });
        let mut args = serde_json::json!({"offset": 10, "line_offset": 20});
        parameter_alias_convert(&schema, &mut args);
        // Canonical wins
        assert_eq!(args["line_offset"], 20);
        assert!(args.get("offset").is_none());
    }

    #[test]
    fn should_leave_alias_untouched_when_schema_defines_alias_key() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "offset": { "type": "number" }
            }
        });
        let mut args = serde_json::json!({"offset": 10});
        parameter_alias_convert(&schema, &mut args);
        // Should stay as "offset" since schema has it
        assert_eq!(args["offset"], 10);
    }

    #[test]
    fn should_coerce_string_to_number_when_schema_type_is_number() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "count": { "type": "number" }
            }
        });
        let mut args = serde_json::json!({"count": "42"});
        numeric_string_convert(&schema, &mut args);
        assert_eq!(args["count"], 42.0);
    }

    #[test]
    fn should_keep_numeric_string_when_schema_type_is_string() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });
        let mut args = serde_json::json!({"name": "42"});
        numeric_string_convert(&schema, &mut args);
        assert_eq!(args["name"], "42");
    }

    #[test]
    fn should_coerce_string_to_integer_when_schema_type_is_integer() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "n_lines": { "type": "integer" }
            }
        });
        let mut args = serde_json::json!({"n_lines": "100"});
        numeric_string_convert(&schema, &mut args);
        assert_eq!(args["n_lines"], 100);
    }

    #[test]
    fn should_hoist_legacy_read_path_to_reads_when_converting_tool_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "reads": { "type": "array" }
            },
            "required": ["reads"]
        });
        let mut args = serde_json::json!({ "path": "src/a.ts", "line_offset": 5 });
        convert_tool_args("Read", &schema, &mut args);
        assert_eq!(args["reads"][0]["path"], "src/a.ts");
        assert_eq!(args["reads"][0]["from_line"], 5);
        assert!(args.get("path").is_none());
    }

    #[test]
    fn should_hoist_legacy_edit_hunk_to_changes_when_converting_tool_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "changes": { "type": "array" }
            },
            "required": ["path", "changes"]
        });
        let mut args = serde_json::json!({
            "path": "a.ts",
            "old_string": "x",
            "new_string": "y",
            "replace_all": true
        });
        convert_tool_args("Edit", &schema, &mut args);
        assert_eq!(args["changes"][0]["old"], "x");
        assert_eq!(args["changes"][0]["new"], "y");
        assert_eq!(args["changes"][0]["all"], true);
    }

    #[test]
    fn should_not_drop_old_string_when_new_string_is_missing_during_hoist() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "changes": { "type": "array" }
            },
            "required": ["path", "changes"]
        });
        let mut args = serde_json::json!({
            "path": "a.ts",
            "old_string": "x"
        });
        convert_tool_args("Edit", &schema, &mut args);
        assert_eq!(args["old_string"], "x");
        assert!(args.get("changes").is_none());
    }

    #[test]
    fn should_hoist_expected_revision_to_revision_when_converting_write_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" },
                "revision": { "type": "string" }
            }
        });
        let mut args = serde_json::json!({
            "path": "a.txt",
            "content": "hello",
            "expected_revision": "deadbeef"
        });
        convert_tool_args("Write", &schema, &mut args);
        assert_eq!(args["revision"], "deadbeef");
        assert!(args.get("expected_revision").is_none());
    }

    #[test]
    fn should_keep_canonical_revision_when_both_forms_are_supplied_for_write() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string" },
                "revision": { "type": "string" }
            }
        });
        let mut args = serde_json::json!({
            "path": "a.txt",
            "content": "hello",
            "revision": "canonical",
            "expected_revision": "legacy"
        });
        convert_tool_args("Write", &schema, &mut args);
        assert_eq!(args["revision"], "canonical");
        assert!(args.get("expected_revision").is_none());
    }
}
