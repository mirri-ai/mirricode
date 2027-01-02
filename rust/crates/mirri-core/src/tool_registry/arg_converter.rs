//! Pre-validation argument conversion.
//!
//! Two converters (matching TypeScript):
//! 1. `parameter_alias_convert` — remaps alias keys to a tool schema's
//!    canonical names when the schema does not define the alias (e.g. Grep may
//!    map `offset` → `line_offset`; Read's schema defines `offset` itself).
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
        hoist_read_legacy_args(args, schema);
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

/// Legacy `reads[]`, `line_offset`, `from_line`, etc. → canonical `path`/`offset`/`limit`.
fn hoist_read_legacy_args(args: &mut Value, schema: &Value) {
    if !schema_has_property(schema, "path") {
        return;
    }
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if obj.contains_key("path") {
        obj.remove("reads");
        obj.remove("files");
        let offset = obj
            .remove("from_line")
            .or_else(|| obj.remove("line_offset"));
        if let Some(v) = offset {
            obj.entry("offset".to_string()).or_insert(v);
        }
        let limit = obj.remove("max_lines").or_else(|| obj.remove("n_lines"));
        if let Some(v) = limit {
            obj.entry("limit".to_string()).or_insert(v);
        }
        return;
    }
    if let Some(reads) = obj.remove("reads") {
        if reads.as_array().is_some_and(|a| a.len() > 1) {
            obj.insert("reads".to_string(), reads);
            return;
        }
        if let Some(entry) = reads.as_array().and_then(|a| a.first()) {
            if let Some(path) = entry.get("path").cloned() {
                obj.insert("path".to_string(), path);
            }
            if let Some(v) = entry.get("from_line").or_else(|| entry.get("line_offset")) {
                obj.insert("offset".to_string(), v.clone());
            }
            if let Some(v) = entry.get("max_lines").or_else(|| entry.get("n_lines")) {
                obj.insert("limit".to_string(), v.clone());
            }
        }
        return;
    }
    if let Some(files) = obj.remove("files")
        && let Some(entry) = files.as_array().and_then(|a| a.first())
        && let Some(path) = entry.get("path").cloned()
    {
        obj.insert("path".to_string(), path);
    }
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
    fn should_leave_multi_entry_reads_for_schema_rejection_when_converting_tool_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" }
            },
            "required": ["path"],
            "additionalProperties": false
        });
        let mut args = serde_json::json!({
            "reads": [
                { "path": "a.rs" },
                { "path": "b.rs" }
            ]
        });
        convert_tool_args("Read", &schema, &mut args);
        assert!(args.get("path").is_none());
        assert_eq!(args["reads"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn should_hoist_legacy_reads_array_to_path_offset_limit_when_converting_tool_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "offset": { "type": "integer" },
                "limit": { "type": "integer" }
            },
            "required": ["path"]
        });
        let mut args = serde_json::json!({
            "reads": [{ "path": "a.rs", "from_line": 5, "max_lines": 20 }]
        });
        convert_tool_args("Read", &schema, &mut args);
        assert_eq!(args["path"], "a.rs");
        assert_eq!(args["offset"], 5);
        assert_eq!(args["limit"], 20);
        assert!(args.get("reads").is_none());
    }

    #[test]
    fn should_hoist_legacy_read_line_offset_to_offset_when_converting_tool_args() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "offset": { "type": "integer" },
                "limit": { "type": "integer" }
            },
            "required": ["path"]
        });
        let mut args = serde_json::json!({ "path": "src/a.ts", "line_offset": 5, "n_lines": 100 });
        convert_tool_args("Read", &schema, &mut args);
        assert_eq!(args["path"], "src/a.ts");
        assert_eq!(args["offset"], 5);
        assert_eq!(args["limit"], 100);
        assert!(args.get("line_offset").is_none());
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
