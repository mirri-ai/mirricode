//! The approval content — the single source of truth for "what this
//! approval shows" (ADR-012).
//!
//! Every delivery line of an ask — the broadcast event, the live ask, the
//! reconnect replay, and the snapshot read faces — carries the same
//! [`ApprovalPayload`]. The content fields are non-optional (and the text
//! fields are [`NonEmptyString`]), so "an approval reached the user with no
//! content" is not a constructible state.

use serde::{Deserialize, Serialize};

/// A non-empty string — constructing one with empty content is a compile-
/// passing but test-rejected operation (ADR-012 decision 2). The
/// approval's `action` and `Generic.summary` are both NonEmptyString, so
/// "approval with no content" is not expressible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonEmptyString(String);

impl NonEmptyString {
    /// Returns `None` for empty / whitespace-only input — callers fall
    /// back to a tool name or refuse the construction.
    pub fn new(s: impl Into<String>) -> Option<Self> {
        let s = s.into();
        (!s.trim().is_empty()).then_some(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NonEmptyString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl serde::Serialize for NonEmptyString {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for NonEmptyString {
    /// Reading back refuses blank content too: a deserialized payload can
    /// never carry the "approval with no content" state either (ADR-012
    /// decision 2), so the wire reading half upholds the same invariant as
    /// [`NonEmptyString::new`].
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        NonEmptyString::new(s).ok_or_else(|| {
            serde::de::Error::custom("a non-empty string must carry content (ADR-012 decision 2)")
        })
    }
}

/// The single source of truth for "what this approval shows" (ADR-012):
/// every delivery line — broadcast event, live ask, reconnect replay,
/// snapshot read faces — carries this exact value. The content fields are
/// non-optional: "approval reached the user with no content" is not a
/// constructible state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalPayload {
    /// The tool whose execution needs approval.
    pub tool_name: String,
    /// Semantic action text (verb + object), derived once from the
    /// display (SDR-008). Never empty.
    pub action: NonEmptyString,
    /// The structured preview (protocol ToolInputDisplay). Non-optional.
    pub display: crate::tool::ToolInputDisplay,
    /// The two-variant user-facing hint (SDR-009 decision 4): a fact the
    /// parameters alone cannot reveal. `None` for the vast majority.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<ApprovalHint>,
    /// The reason the policy chain asked — telemetry/hook-bound. The
    /// broadcast event projection strips it (ADR-012: internal policy
    /// identifiers stay out of the UI wire), while the ask / replay / REST
    /// read faces DO carry it (their telemetry and hook consumers read
    /// it); no client renders it to the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The engine approval-rule facet, the pattern an "always allow"
    /// upgrade memorizes. `None` when the tool reported none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_rule: Option<String>,
    /// The directory this ask offers for once/session/persist granting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_dir: Option<String>,
    /// The requesting member's full agent id (`agent-<uuid>`), present
    /// only when the flow runs as a member (supervision B1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The engine turn that asked, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<u64>,
    /// The tool call the approval gates, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// A user-facing fact the parameters alone cannot reveal — the only two
/// legal kinds (SDR-009 decision 4). Internal policy identifiers are not
/// constructible here; they stay in telemetry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalHint {
    /// A resolution fact contradicting the parameters (e.g. the domain
    /// actually resolves to a private-network address; the path lands
    /// outside the workspace).
    ResolvedFact { text: NonEmptyString },
    /// The action touches an OS-protected area and may trigger a system
    /// authorization prompt.
    ProtectedArea { text: NonEmptyString },
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Given a payload with optional fields absent, when serialized, then
    /// only the mandatory content fields appear — hint/reason/etc. never
    /// emit null keys (wire hygiene for the event line).
    #[test]
    fn should_omit_optional_keys_when_absent_when_serialized() {
        let payload = ApprovalPayload {
            tool_name: "Bash".into(),
            action: NonEmptyString::new("run `ls`").unwrap(),
            display: crate::tool::ToolInputDisplay::Command {
                command: "ls".into(),
                cwd: None,
                danger: None,
            },
            hint: None,
            reason: None,
            approval_rule: None,
            grant_dir: None,
            agent_id: None,
            turn_id: None,
            tool_call_id: None,
        };
        let v = serde_json::to_value(&payload).unwrap();
        let obj = v.as_object().unwrap();
        assert!(obj.contains_key("tool_name"));
        assert!(obj.contains_key("action"));
        assert!(obj.contains_key("display"));
        assert!(!obj.contains_key("hint"));
        assert!(!obj.contains_key("reason"));
    }

    /// Given an empty string, when constructing a NonEmptyString, then it
    /// is refused — the approval content cannot be blank (ADR-012 d2).
    #[test]
    fn should_refuse_empty_content_when_constructing_non_empty_string() {
        assert!(NonEmptyString::new("").is_none());
        assert!(NonEmptyString::new("   ").is_none());
        assert!(NonEmptyString::new("x").is_some());
    }

    /// Given a hint, when serialized, then the wire carries the tagged
    /// kind and the bare text — the UI switches on `kind` alone.
    #[test]
    fn should_serialize_hint_with_snake_case_kind_when_present() {
        let hint = ApprovalHint::ProtectedArea {
            text: NonEmptyString::new("touches ~/.ssh").unwrap(),
        };
        assert_eq!(
            serde_json::to_value(&hint).unwrap(),
            serde_json::json!({ "kind": "protected_area", "text": "touches ~/.ssh" })
        );
    }

    /// Given a payload carrying a hint, when serialized, then the hint
    /// rides under its own key and reads back as the same enum value —
    /// the event, the live ask, the replay and the REST row all parse it.
    #[test]
    fn should_round_trip_the_hint_through_the_payload_when_present() {
        let payload = ApprovalPayload {
            tool_name: "FetchURL".into(),
            action: NonEmptyString::new("fetch `http://10.0.0.1/`").unwrap(),
            display: crate::tool::ToolInputDisplay::UrlFetch {
                url: "http://10.0.0.1/".into(),
            },
            hint: Some(ApprovalHint::ResolvedFact {
                text: NonEmptyString::new("this address resolves to a private-network host")
                    .unwrap(),
            }),
            reason: None,
            approval_rule: None,
            grant_dir: None,
            agent_id: None,
            turn_id: None,
            tool_call_id: None,
        };
        let wire = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            wire["hint"],
            serde_json::json!({
                "kind": "resolved_fact",
                "text": "this address resolves to a private-network host",
            })
        );
        let read_back: ApprovalPayload = serde_json::from_value(wire).unwrap();
        assert_eq!(read_back.hint, payload.hint);
    }
}
