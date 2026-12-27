//! `tool_select` — the usage history behind `select_tools`.
//!
//! Progressive disclosure itself lives in
//! [`ToolManager`](crate::tool_registry::ToolManager): which MCP tools exist,
//! which are loaded, and whether disclosure is on are registry state, and
//! `select_tools` reads its verdicts there. This module holds only what the
//! registry does not: the order in which the session's tools were used, so a
//! future ordering policy has a history to shape from.
//!
//! It once carried a second, independently maintained deferred/loaded set and
//! the old three-mode disclosure policy. That duplicate state is what let the
//! model be told that a tool it could see in the catalog did not exist, so it
//! was removed rather than kept in sync.

/// The usage history of the session's tools.
pub struct ToolSelectService {
    /// Tool names in order of use (most recent at the end). Each tool appears
    /// at most once; reusing a tool moves it to the end.
    history: Vec<String>,
}

impl Default for ToolSelectService {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolSelectService {
    /// Create a service with an empty history.
    pub fn new() -> Self {
        Self {
            history: Vec::new(),
        }
    }

    /// Record that a tool was used, for history-based shaping.
    ///
    /// Each tool appears at most once in the history; reusing a tool moves it
    /// to the most-recent position.
    pub fn record_usage(&mut self, name: &str) {
        self.history.retain(|used| used != name);
        self.history.push(name.to_string());
    }

    /// Order a set of tools by recency of use, then alphabetically.
    ///
    /// Recently used tools come first (most recent first); the remaining tools
    /// follow in alphabetical order. Names in the history that the caller did
    /// not offer are ignored.
    pub fn shape_history(&self, available: &[String]) -> Vec<String> {
        let mut result: Vec<String> = Vec::new();
        // Most recently used first: walk history in reverse.
        for used in self.history.iter().rev() {
            if available.iter().any(|name| name == used)
                && !result.iter().any(|already| already == used)
            {
                result.push(used.clone());
            }
        }
        // Remaining tools, alphabetical.
        let mut rest: Vec<&String> = available
            .iter()
            .filter(|name| !result.iter().any(|already| already == *name))
            .collect();
        rest.sort();
        for name in rest {
            result.push(name.clone());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_put_recently_used_tools_first_when_shaping_history() {
        // Given a service that has used "write" then "read" (most recent last)
        let mut svc = ToolSelectService::new();
        svc.record_usage("write");
        svc.record_usage("read");
        // When shaping the available tool list
        let ordered =
            svc.shape_history(&["bash".to_string(), "read".to_string(), "write".to_string()]);
        // Then "read" (most recent) comes first, then "write", then "bash" (alpha)
        assert_eq!(ordered, vec!["read", "write", "bash"]);
    }

    #[test]
    fn should_order_unused_tools_alphabetically_when_shaping_history() {
        // Given a service with no usage history
        let svc = ToolSelectService::new();
        // When shaping an available list
        let ordered = svc.shape_history(&[
            "zebra".to_string(),
            "alpha".to_string(),
            "mango".to_string(),
        ]);
        // Then the result is fully alphabetical
        assert_eq!(ordered, vec!["alpha", "mango", "zebra"]);
    }

    #[test]
    fn should_move_reused_tool_to_most_recent_when_used_again() {
        // Given a service that used "read" then "write"
        let mut svc = ToolSelectService::new();
        svc.record_usage("read");
        svc.record_usage("write");
        // When "read" is used again
        svc.record_usage("read");
        // Then shaping puts "read" first (most recent)
        let ordered = svc.shape_history(&["read".to_string(), "write".to_string()]);
        assert_eq!(ordered, vec!["read", "write"]);
        // And "read" appears only once in history
        assert_eq!(
            svc.history.iter().filter(|h| h.as_str() == "read").count(),
            1
        );
    }

    #[test]
    fn should_ignore_used_tools_that_the_caller_does_not_offer() {
        // Given a service that used a tool which is no longer available
        let mut svc = ToolSelectService::new();
        svc.record_usage("retired");
        // When shaping the current list
        let ordered = svc.shape_history(&["b".to_string(), "a".to_string()]);
        // Then the retired name does not leak into the result
        assert_eq!(ordered, vec!["a", "b"]);
    }
}
