//! Command-fence telemetry (P-006 M1): the turn-flow seam that reports
//! auto-mode command runs the fence could not confine.
//!
//! The fence resolver ([`crate::tools::fence_policy::CommandFencePolicy`])
//! runs several layers below the turn flow — inside the Bash, background
//! Bash, and PowerShell tools — and those tools hold no telemetry handle by
//! design. The bypass decision therefore rides the tool result's
//! [`note`](crate::tool::ToolResult::note) channel (model-visible,
//! UI-invisible, never persisted): a tool appends [`AUTO_BYPASS_NOTE_PREFIX`]
//! plus the `{command_hash}` to its note, the turn's finalize hook completes
//! that shorthand with the allow-root count ([`AutoBypass::complete_with`]),
//! emits [`TelemetryEvent::CommandFenceAutoBypass`], and strips the marker.
//!
//! The marker is a suffix, not a whole-note claim: a tool is free to put its
//! own content on the note, and the marker rides after it. It never survives
//! the finalize read, so nothing downstream (dedup, truncation, the persisted
//! context) can mistake telemetry bookkeeping for a tool instruction.

use crate::telemetry::TelemetryEvent;
use crate::tool::ToolResult;

/// The marker prefix an auto-bypassed run carries on its result note.
///
/// The payload is `{command_hash} roots_len={roots_len}` — the std
/// `DefaultHasher` digest of the command text and the allow-root count the
/// fence would have enforced. The raw command never rides the marker.
pub const AUTO_BYPASS_NOTE_PREFIX: &str = "[command-fence] auto-bypass ";

/// One run's bypass decision, as the tool hands it across the note channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoBypass {
    /// The `DefaultHasher` digest of the command text.
    pub command_hash: u64,
    /// The allow roots the fence would have enforced for this session.
    pub roots_len: usize,
}

impl AutoBypass {
    /// Complete a shorthand marker on `result.note` with `roots_len` and
    /// hand the result to [`take`] — the hooks layer's one-step read.
    ///
    /// The tool side owns the command digest only (it holds neither the
    /// telemetry handle nor a reason to read the workspace sandbox); the
    /// root count is a property the hooks layer holds. Completing here keeps
    /// the marker's two halves in one module instead of teaching the reader
    /// a per-caller shape.
    pub fn complete_with(roots_len: usize, result: &mut ToolResult) -> Option<AutoBypass> {
        stamp(result, roots_len);
        take(result)
    }
}

/// The note suffix a command tool appends for an auto-bypassed run — the
/// half of the marker it owns (the command's digest).
pub fn auto_bypass_note_suffix(command_hash: u64) -> String {
    format!("{AUTO_BYPASS_NOTE_PREFIX}{command_hash}")
}

/// Complete a shorthand marker sitting on `result.note` with the root count.
///
/// Idempotent: an already-complete marker keeps its digest and takes the new
/// count. A note without the marker is untouched.
fn stamp(result: &mut ToolResult, roots_len: usize) {
    let Some(note) = result.note.as_mut() else {
        return;
    };
    let Some(start) = note.rfind(AUTO_BYPASS_NOTE_PREFIX) else {
        return;
    };
    let Some((hash, _)) = parse_marker(&note[start + AUTO_BYPASS_NOTE_PREFIX.len()..]) else {
        return;
    };
    note.truncate(start + AUTO_BYPASS_NOTE_PREFIX.len());
    note.push_str(&hash.to_string());
    note.push_str(" roots_len=");
    note.push_str(&roots_len.to_string());
}

/// Parse a marker's payload (`{command_hash}[ roots_len={n}]`) into its
/// digest and, when already completed, its root count.
fn parse_marker(payload: &str) -> Option<(u64, Option<usize>)> {
    let mut fields = payload.split_whitespace();
    let hash = fields.next().and_then(|value| value.parse::<u64>().ok())?;
    let roots_len = fields
        .next()
        .and_then(|value| value.strip_prefix("roots_len="))
        .and_then(|value| value.parse::<usize>().ok());
    Some((hash, roots_len))
}

/// Read the bypass decision off a result and strip the marker.
///
/// Returns `Some(AutoBypass)` only for a complete marker. Any marker is
/// removed from the note regardless of completeness, so an incomplete one
/// can never reach the persisted context or a later reader.
pub fn take(result: &mut ToolResult) -> Option<AutoBypass> {
    let note = result.note.as_mut()?;
    let start = note.rfind(AUTO_BYPASS_NOTE_PREFIX)?;
    let parsed = parse_marker(&note[start + AUTO_BYPASS_NOTE_PREFIX.len()..]);

    note.truncate(start);
    note.truncate(note.trim_end().len());
    if note.is_empty() {
        result.note = None;
    }

    let (command_hash, roots_len) = parsed?;
    Some(AutoBypass {
        command_hash,
        roots_len: roots_len?,
    })
}

/// Strip any marker from a result without deriving a decision — the
/// gate-closed path: a dark fence reports nothing, but bookkeeping still
/// never reaches the persisted context.
pub fn strip(result: &mut ToolResult) {
    let Some(note) = result.note.as_mut() else {
        return;
    };
    let Some(start) = note.rfind(AUTO_BYPASS_NOTE_PREFIX) else {
        return;
    };
    note.truncate(start);
    note.truncate(note.trim_end().len());
    if note.is_empty() {
        result.note = None;
    }
}

/// The telemetry event for one bypass decision.
pub fn event(bypass: AutoBypass) -> TelemetryEvent {
    TelemetryEvent::CommandFenceAutoBypass {
        roots_len: bypass.roots_len,
        command_hash: bypass.command_hash,
    }
}

/// The std `DefaultHasher` digest of a command text — never the text itself.
pub fn command_hash(command: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    command.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Given an auto-bypassed run's shorthand marker, when the hooks layer
    /// completes it with the root count, then it reads back the exact
    /// decision — the command digest and the roots the fence would have
    /// enforced.
    #[test]
    fn should_round_trip_the_bypass_decision_when_the_marker_is_completed() {
        // Given
        let hash = command_hash("echo hello");
        let mut result = ToolResult::success(String::new());
        result.note = Some(auto_bypass_note_suffix(hash));

        // When
        let bypass = AutoBypass::complete_with(9, &mut result);

        // Then
        assert_eq!(
            bypass,
            Some(AutoBypass {
                command_hash: hash,
                roots_len: 9,
            })
        );
        assert_eq!(result.note, None, "the marker never survives the read");
    }

    /// Given a result whose note carries tool content before the marker,
    /// when the hooks layer reads the bypass, then the tool content stays
    /// and only the marker is removed.
    #[test]
    fn should_keep_the_tool_note_when_stripping_the_marker() {
        // Given
        let hash = command_hash("ls");
        let mut result = ToolResult::success(String::new());
        result.note = Some(format!("tool-content {}", auto_bypass_note_suffix(hash)));

        // When
        let bypass = AutoBypass::complete_with(3, &mut result);

        // Then
        assert_eq!(bypass.map(|decision| decision.command_hash), Some(hash));
        assert_eq!(result.note.as_deref(), Some("tool-content"));
    }

    /// Given an auto-bypassed run whose marker was never completed with the
    /// root count (the call was blocked before execution), when the hooks
    /// layer reads the note, then no event is derived and the marker is
    /// gone — an incomplete marker is bookkeeping, not a decision.
    #[test]
    fn should_drop_an_incomplete_marker_when_no_root_count_arrived() {
        // Given
        let mut result = ToolResult::success(String::new());
        result.note = Some(auto_bypass_note_suffix(command_hash("ls")));

        // When
        let bypass = take(&mut result);

        // Then
        assert_eq!(bypass, None);
        assert_eq!(result.note, None);
    }

    /// Given a result with no marker, when the hooks layer reads it, then
    /// the note is untouched.
    #[test]
    fn should_leave_the_note_untouched_when_no_marker_is_present() {
        // Given
        let mut result = ToolResult::success(String::new());
        result.note = Some("a plain note".to_string());

        // When
        let bypass = take(&mut result);

        // Then
        assert_eq!(bypass, None);
        assert_eq!(result.note.as_deref(), Some("a plain note"));
    }

    /// Given a command text, when the marker is built and the event is
    /// derived, then the payload carries the digest and the root count and
    /// never the command text (telemetry must not become a command log).
    #[test]
    fn should_never_carry_the_command_text_when_building_the_event() {
        // Given
        let command = "rm -rf /tmp/should-not-leak";
        let hash = command_hash(command);
        let mut result = ToolResult::success(String::new());
        result.note = Some(auto_bypass_note_suffix(hash));
        let bypass = AutoBypass::complete_with(4, &mut result).expect("complete marker");

        // When
        let event = event(bypass);
        let props = event.to_properties();

        // Then
        assert_eq!(event.event_name(), "command_fence_auto_bypass");
        assert_eq!(props.len(), 2, "no property beyond the decision fields");
        assert_eq!(
            props.get("command_hash"),
            Some(&crate::telemetry::TelemetryValue::Int(hash as i64))
        );
        assert_eq!(
            props.get("roots_len"),
            Some(&crate::telemetry::TelemetryValue::Int(4))
        );
    }

    /// Given an already-completed marker, when the hooks layer completes it
    /// again (a re-entry), then the digest survives and the new root count
    /// wins — `stamp` must tolerate its own output.
    #[test]
    fn should_keep_the_digest_when_a_completed_marker_is_completed_again() {
        // Given
        let hash = command_hash("cargo test");
        let mut result = ToolResult::success(String::new());
        result.note = Some(auto_bypass_note_suffix(hash));
        AutoBypass::complete_with(4, &mut result);
        result.note = Some(format!(
            "{} {}",
            result.note.as_deref().unwrap_or_default(),
            auto_bypass_note_suffix(hash)
        ));

        // When
        let bypass = AutoBypass::complete_with(6, &mut result);

        // Then
        assert_eq!(
            bypass,
            Some(AutoBypass {
                command_hash: hash,
                roots_len: 6,
            })
        );
    }

    /// Given the same command text twice, when its marker is built, then the
    /// digest is stable — the event correlates a repeated command without
    /// ever carrying it.
    #[test]
    fn should_stay_stable_when_the_same_command_is_hashed_twice() {
        assert_eq!(command_hash("make test"), command_hash("make test"));
        assert_ne!(command_hash("make test"), command_hash("make lint"));
    }
}
