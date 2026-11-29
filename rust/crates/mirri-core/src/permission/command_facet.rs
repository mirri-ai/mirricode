//! Command-level facet matching for Bash permission rules.
//!
//! Pure functions, no I/O (apart from the sandbox classification delegated to
//! [`WorkspacePaths`]). The DSL parser in `rule_match.rs` decides how a rule
//! string is parsed; this module decides how a *command text* is matched
//! against the argument pattern of such a rule (`Bash(git *)` → `git *`).
//!
//! Pattern semantics are [`globset`] semantics, identical to the tool-name
//! matching in `rule_match.rs` (`*` crosses `/`, no negation support).
//!
//! Segmentation is quote-aware but deliberately shallow: a small quote/escape
//! state machine with here-doc body skipping, no command-substitution
//! parsing. A segment that contains a substitution or carries an
//! unresolvable shape (unclosed quote, unterminated here-doc) is
//! [`CommandSegment::Unparsed`] and conservatively never matches (the call
//! falls through to an ask, it is never denied by this module).

use std::path::{Path, PathBuf};

use globset::Glob;

use crate::tools::{PathClassification, WorkspacePaths};

/// One `&&` / `||` / `;` / `|` / newline separated piece of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSegment {
    /// A whitespace-normalized segment that can be matched against patterns.
    Resolved(String),
    /// A segment that cannot be reasoned about statically (command
    /// substitution). Never matches any pattern.
    Unparsed,
}

/// Escape `command` so it matches only itself when used as a glob pattern.
///
/// Glob metacharacters and backslashes are backslash-escaped; a leading `!`
/// is escaped too so the facet can never be read as a negated pattern.
pub fn escape_facet(command: &str) -> String {
    let mut out = String::with_capacity(command.len() + 2);
    for (i, c) in command.chars().enumerate() {
        let needs_escape = matches!(c, '*' | '?' | '[' | ']' | '{' | '}' | '(' | ')' | '\\')
            || (i == 0 && c == '!');
        if needs_escape {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Remove glob escapes: a backslash makes the next character literal.
fn unescape(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn normalize_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One piece of a command produced by the quote-aware splitter (PG-ADR-1).
pub(crate) struct RawSegment<'a> {
    /// The segment text as written.
    pub(crate) text: &'a str,
    /// The segment carries a shape the matcher cannot reason about (an
    /// unclosed quote, an unterminated here-doc): never matches any rule,
    /// falls through to an ask.
    pub(crate) suspect: bool,
}

#[derive(PartialEq)]
enum Scan {
    Normal,
    Single,
    Double,
}

/// Split `command` into raw segments. Separators (`&&`, `||`, `|`, `|&`,
/// `;`, lone `&`, newline) split only in the Normal state; single/double
/// quotes suppress splitting and escapes; a word-initial `#` comment runs
/// to end of line and is syntactically inert. A here-doc (`<<`/`<<-`
/// marker) flushes its marker line at the line's newline and skips the
/// body whole (up to the delimiter line) — the body never splits and stays
/// invisible to segment judgments. A segment whose quote is never closed,
/// or the marker line of an unterminated here-doc, is `suspect`.
fn split_raw(command: &str) -> Vec<RawSegment<'_>> {
    let bytes = command.as_bytes();
    let mut parts: Vec<RawSegment<'_>> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut state = Scan::Normal;
    let mut suspect = false;
    // A `<<`-marker seen on the current line: the body starts after this
    // line's newline and runs to the delimiter line.
    let mut heredoc: Option<String> = None;
    let mut heredoc_strip_tabs = false;

    macro_rules! flush {
        ($end:expr) => {
            if $end > start {
                parts.push(RawSegment {
                    text: &command[start..$end],
                    suspect,
                });
            }
            suspect = false;
        };
    }

    while i < bytes.len() {
        let c = bytes[i];
        match state {
            Scan::Single => {
                if c == b'\'' {
                    state = Scan::Normal;
                }
                i += 1;
            }
            Scan::Double => {
                if c == b'\\' {
                    i += 1; // escaped char is literal
                } else if c == b'"' {
                    state = Scan::Normal;
                }
                i += 1;
            }
            Scan::Normal => {
                if c == b'\\' {
                    i += 2; // escaped char never acts as separator/marker
                } else if c == b'\'' {
                    state = Scan::Single;
                    i += 1;
                } else if c == b'"' {
                    state = Scan::Double;
                    i += 1;
                } else if c == b'#'
                    && (i == 0
                        || bytes[i - 1].is_ascii_whitespace()
                        || matches!(bytes[i - 1], b';' | b'|' | b'&' | b'('))
                {
                    // Word-initial `#` starts a comment: skip to end of
                    // line. Comment text never acts as syntax — separators
                    // and here-doc markers inside it are inert (US-PG1).
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                } else if c == b'<'
                    && bytes.get(i + 1) == Some(&b'<')
                    && bytes.get(i + 2) != Some(&b'<')
                    && (i == 0 || bytes[i - 1] != b'<')
                {
                    // Here-doc marker: parse the delimiter word, skipping
                    // whitespace after the marker (`cat << EOF`). The
                    // previous-byte guard keeps `<<<` here-strings from
                    // arming at the middle `<`.
                    let mut j = i + 2;
                    let mut strip = false;
                    if bytes.get(j) == Some(&b'-') {
                        strip = true;
                        j += 1;
                    }
                    while matches!(bytes.get(j), Some(b' ' | b'\t')) {
                        j += 1;
                    }
                    let mut delim = String::new();
                    let mut quote: Option<u8> = None;
                    while j < bytes.len() {
                        let d = bytes[j];
                        if quote == Some(d) {
                            quote = None;
                        } else if quote.is_some() {
                            delim.push(d as char);
                        } else if d == b'\'' || d == b'"' {
                            quote = Some(d);
                        } else if d.is_ascii_whitespace() || matches!(d, b'>' | b'|' | b'&' | b';')
                        {
                            break;
                        } else {
                            delim.push(d as char);
                        }
                        j += 1;
                    }
                    if !delim.is_empty() {
                        heredoc = Some(delim);
                        heredoc_strip_tabs = strip;
                    }
                    i = j;
                } else if c == b'\n' && heredoc.is_some() {
                    // The marker line's newline is a real separator: the
                    // marker line flushes as its own segment here. The body
                    // runs from the next line to the delimiter line and is
                    // swallowed whole (PG-ADR-2 — invisible to segment
                    // judgments).
                    let delim = heredoc.take().unwrap();
                    let mut k = i + 1;
                    let mut consumed_end = None;
                    while k <= bytes.len() {
                        let line_end = command[k..]
                            .find('\n')
                            .map(|p| k + p)
                            .unwrap_or(bytes.len());
                        let mut line = &command[k..line_end];
                        if heredoc_strip_tabs {
                            line = line.trim_start_matches('\t');
                        }
                        if line == delim {
                            consumed_end = Some(line_end);
                            break;
                        }
                        if line_end == bytes.len() {
                            break; // unterminated here-doc
                        }
                        k = line_end + 1;
                    }
                    match consumed_end {
                        Some(end) => {
                            // Body + delimiter line swallowed; the next
                            // segment starts past the delimiter line.
                            flush!(i);
                            i = end + 1;
                            start = i;
                        }
                        None => {
                            // Unterminated here-doc: unresolvable shape —
                            // the marker line segment is suspect and never
                            // matches.
                            suspect = true;
                            flush!(i);
                            i = bytes.len();
                            start = bytes.len();
                        }
                    }
                } else {
                    // Separator handling (unchanged two-char lookahead).
                    let prev = if i > 0 { bytes[i - 1] } else { b' ' };
                    let next = bytes.get(i + 1).copied();
                    let op_len = match c {
                        b'&' if next == Some(b'&') => 2,
                        b'&' if matches!(prev, b'>' | b'<') || next == Some(b'>') => 0,
                        b'&' => 1,
                        b'|' if matches!(next, Some(b'|') | Some(b'&')) => 2,
                        b'|' | b';' | b'\n' => 1,
                        _ => 0,
                    };
                    if op_len == 0 {
                        i += 1;
                    } else {
                        flush!(i);
                        i += op_len;
                        start = i;
                    }
                }
            }
        }
    }
    if state != Scan::Normal {
        suspect = true; // unclosed quote
    }
    // Final flush: no reset of `suspect` after this (nothing scans further).
    if bytes.len() > start {
        parts.push(RawSegment {
            text: &command[start..],
            suspect,
        });
    }
    parts
        .into_iter()
        .filter(|p| !p.text.trim().is_empty())
        .collect()
}

fn has_substitution(segment: &str) -> bool {
    segment.contains('`') || ["$(", "${", "<(", ">("].iter().any(|p| segment.contains(p))
}

/// Split `command` into segments; suspect and substituted pieces are
/// [`CommandSegment::Unparsed`] and never match.
pub fn split_command_segments(command: &str) -> Vec<CommandSegment> {
    split_raw(command)
        .into_iter()
        .map(|raw| {
            if raw.suspect || has_substitution(raw.text) {
                CommandSegment::Unparsed
            } else {
                CommandSegment::Resolved(normalize_whitespace(raw.text))
            }
        })
        .collect()
}

/// A conservative "definitely dangerous" classifier for the user-facing
/// danger hint (ADR-012 decision 7): shallow segment checks over the
/// command text — the same shallow parse the facet splitter uses.
/// Returns a short user-facing fact when the command is definitely
/// destructive; `None` means "no certain danger signal" (NOT "safe").
pub fn danger_reason(command: &str) -> Option<&'static str> {
    for raw in split_raw(command) {
        let s = normalize_whitespace(raw.text);
        let s = s.as_str();
        if let Some(rest) = s.strip_prefix("sudo ")
            && !rest.trim().is_empty()
        {
            return Some("this command runs with elevated (sudo) privileges");
        }
        if let Some(rest) = s.strip_prefix("rm ")
            // A comma after an `rm` segment means the command text lists
            // several shell commands in one line (`rm -rf a, rm -rf b`) —
            // check each listed command, not just the first.
            && rest.split(',').any(is_recursive_force_delete_of_an_outside_target)
        {
            return Some("this command recursively force-deletes outside the workspace");
        }
        if s.starts_with("mkfs")
            || s.starts_with("dd if=")
            || s.starts_with("shutdown")
            || s.starts_with("reboot")
        {
            return Some("this command can destroy data or take the machine down");
        }
    }
    None
}

/// `-r` / `-R` plus `-f` on one `rm` invocation (bundled or separate
/// flags), targeting a path outside the workspace: absolute, home-rooted,
/// or anything containing a `..` component.
fn is_recursive_force_delete_of_an_outside_target(rm_args: &str) -> bool {
    let tokens: Vec<&str> = rm_args.split_whitespace().collect();
    let recursive = tokens.iter().any(|flag| {
        matches!(
            *flag,
            "--recursive" | "--recursive-force" | "--force-recursive"
        ) || flag
            .strip_prefix('-')
            .is_some_and(|short| !short.starts_with('-') && short.contains(['r', 'R']))
    });
    let force = tokens.iter().any(|flag| {
        matches!(*flag, "--force")
            || flag
                .strip_prefix('-')
                .is_some_and(|short| !short.starts_with('-') && short.contains('f'))
    });
    let outside_target = tokens
        .iter()
        .filter(|tok| !tok.starts_with('-'))
        .any(|target| {
            let unquoted = target.trim_matches(['"', '\'']);
            unquoted.starts_with('/') || unquoted.starts_with('~') || unquoted.contains("..")
        });
    recursive && force && outside_target
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    Glob::new(pattern)
        .map(|g| g.compile_matcher().is_match(text))
        .unwrap_or(false)
}

/// Whether `command` is covered by the rule argument `pattern`.
///
/// Hits when the whole command equals the (unescaped) pattern, or when every
/// segment matches the pattern and none is [`CommandSegment::Unparsed`].
pub fn command_matches_pattern(command: &str, pattern: &str) -> bool {
    let normalized = normalize_whitespace(command);
    if normalized.is_empty() {
        return false;
    }
    if normalized == normalize_whitespace(&unescape(pattern)) {
        return true;
    }
    let segments = split_command_segments(command);
    !segments.is_empty()
        && segments.iter().all(|seg| match seg {
            CommandSegment::Resolved(text) => glob_matches(pattern, text),
            CommandSegment::Unparsed => false,
        })
}

/// Quote-aware whitespace tokenization: every quote delimiter is
/// stripped and adjacent quoted groups join into one token (`a"b"c` →
/// `abc`, `"x y""z"` → `x yz`). An unterminated quote keeps the remainder
/// as one token (conservative: the caller's metacharacter screen still
/// declines expansions).
pub(crate) fn shell_tokens(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in segment.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        tokens.push(cur);
    }
    tokens
}

/// Recognize `cd` / `chdir` / `pushd` (also behind `builtin` / `command`) and
/// return the statically known target.
///
/// Returns `None` when the segment is not a directory switch, has no target
/// (`cd` alone), uses `cd -`, or the target contains an expansion (`$`,
/// backtick, glob characters). A `~`-prefixed target is returned verbatim;
/// callers must not treat it as workspace-relative.
///
/// **Backslash is platform-dependent.** On POSIX it introduces an escape
/// sequence (`cd foo\ bar`), so a token carrying one is not a static target
/// and is declined. On Windows it is *the* path separator: declining it there
/// declined every absolute path, which silently disabled the whole
/// outside-directory review — `cd C:\somewhere\outside && ...` returned `None`
/// and `BashExecutionDirectoryAskPolicy` never asked. The Bash tool layer
/// performs no cwd validation of its own, so on Windows that ask is the only
/// review such a command ever gets.
///
pub fn extract_directory_switch(segment: &str) -> Option<PathBuf> {
    let mut tokens = shell_tokens(segment).into_iter().peekable();
    while matches!(tokens.peek(), Some(head) if head == "builtin" || head == "command") {
        tokens.next();
    }
    if !matches!(tokens.next()?.as_str(), "cd" | "chdir" | "pushd") {
        return None;
    }
    let mut target = None;
    for token in tokens {
        if target.is_none() && token.starts_with('-') && token != "-" {
            continue; // options such as -P, -L, --
        }
        if target.is_some() {
            return None; // extra arguments: not a plain switch
        }
        target = Some(token);
    }
    let target = target?;
    // The expansion/glob metacharacters are shell syntax on every platform.
    // The backslash is only an escape introducer on POSIX — see the doc above.
    let metacharacters: &[char] = if cfg!(windows) {
        &['$', '`', '*', '?', '[', '{']
    } else {
        &['$', '`', '*', '?', '[', '{', '\\']
    };
    if target.is_empty() || target == "-" || target.contains(metacharacters) {
        return None;
    }
    Some(PathBuf::from(target))
}

fn is_static_workspace_dir(target: &Path, workspace: &WorkspacePaths) -> bool {
    if target.to_string_lossy().starts_with('~') {
        return false;
    }
    matches!(workspace.classify(target), PathClassification::Inside(_))
}

/// Drop statically resolvable, in-workspace directory-switch segments so that
/// `cd src && git status` is matched as `git status`. Remaining segments are
/// re-joined with ` && `; an all-`cd` command yields an empty string. The
/// result is for rule matching only — the original separators are lost, so it
/// must never be executed.
pub fn strip_resolved_dir_segments(command: &str, workspace: &WorkspacePaths) -> String {
    split_raw(command)
        .into_iter()
        .filter(|raw| {
            has_substitution(raw.text)
                || raw.suspect
                || !extract_directory_switch(raw.text)
                    .is_some_and(|target| is_static_workspace_dir(&target, workspace))
        })
        .map(|raw| normalize_whitespace(raw.text))
        .collect::<Vec<_>>()
        .join(" && ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_hit_the_whole_command_when_the_pattern_equals_it() {
        assert!(command_matches_pattern("git status", "git status"));
    }

    #[test]
    fn should_miss_when_only_the_first_word_matches() {
        assert!(!command_matches_pattern("git push", "git"));
    }

    #[test]
    fn should_hit_when_every_segment_matches_a_wildcard_rule() {
        assert!(command_matches_pattern("git status && git log", "git *"));
    }

    #[test]
    fn should_miss_when_a_segment_is_not_covered() {
        assert!(!command_matches_pattern(
            "git status && rm -rf /",
            "git status"
        ));
    }

    #[test]
    fn should_split_pipe_or_before_single_pipe() {
        assert_eq!(
            split_command_segments("a || b"),
            vec![
                CommandSegment::Resolved("a".into()),
                CommandSegment::Resolved("b".into())
            ]
        );
        assert_eq!(split_command_segments("a | b ; c\nd").len(), 4);
    }

    #[test]
    fn should_treat_a_segment_with_command_substitution_as_unmatched() {
        assert_eq!(
            split_command_segments("echo $(rm x)"),
            vec![CommandSegment::Unparsed]
        );
        assert!(!command_matches_pattern("git `rm x`", "git *"));
    }

    #[test]
    fn should_escape_glob_metacharacters_when_generating_a_facet() {
        let facet = escape_facet("rm *");
        assert!(command_matches_pattern("rm *", &facet));
        assert!(!command_matches_pattern("rm -rf /", &facet));
    }

    #[test]
    fn should_not_turn_a_facet_into_a_negation_when_the_command_starts_with_a_bang() {
        let facet = escape_facet("!x");
        assert!(facet.starts_with("\\!"));
        assert!(command_matches_pattern("!x", &facet));
        assert!(!command_matches_pattern("ls", &facet));
    }

    #[test]
    fn should_split_a_single_ampersand_so_a_backgrounded_tail_cannot_ride_along() {
        assert!(!command_matches_pattern("sleep 1 & rm -rf x", "sleep *"));
        assert!(command_matches_pattern("sleep 1 & sleep 2", "sleep *"));
        // Redirect forms stay one segment.
        assert_eq!(split_command_segments("ls 2>&1").len(), 1);
        assert_eq!(split_command_segments("ls &> out").len(), 1);
        assert_eq!(split_command_segments("a |& b").len(), 2);
    }

    #[test]
    fn should_treat_process_substitution_as_unmatched() {
        for cmd in ["cat <(rm x)", "tee >(rm x)", "echo ${IFS}x"] {
            assert_eq!(split_command_segments(cmd), vec![CommandSegment::Unparsed]);
        }
        assert!(!command_matches_pattern("cat <(ls)", "cat *"));
    }

    #[test]
    fn should_miss_when_an_unparsed_segment_sits_in_a_matching_compound() {
        assert!(!command_matches_pattern("git status && git `x`", "git *"));
    }

    #[test]
    fn should_miss_an_empty_command_even_with_an_empty_pattern() {
        assert!(!command_matches_pattern("  ", ""));
    }

    /// Given a definitely destructive command, when classified, then a
    /// user-facing danger fact is reported; workspace-relative deletes
    /// and ordinary commands report none (conservative — None is not
    /// "safe").
    #[test]
    fn should_report_danger_only_for_definitely_dangerous_commands_when_classified() {
        assert!(danger_reason("rm -rf /").is_some());
        assert!(danger_reason("rm -rf ~/src").is_some());
        assert!(danger_reason("sudo apt install x").is_some());
        assert!(danger_reason("echo hi && sudo reboot").is_some());
        assert!(danger_reason("rm -rf build").is_none());
        assert!(danger_reason("ls -la").is_none());
        assert!(danger_reason("git status").is_none());
    }

    /// Given an `rm` whose flags or targets only partly match the danger
    /// shape, when classified, then no danger is reported — separate
    /// flags, an outside target without `-f`, a relative delete, the
    /// mid-token `r`/`f` of long flags, and a `$HOME`-rooted target (a
    /// variable, not a statically known outside path) are not "definitely
    /// dangerous".
    #[test]
    fn should_ignore_the_partial_rm_shapes_when_the_recursive_force_outside_shape_is_absent() {
        assert!(danger_reason("rm -r -f /tmp/x").is_some());
        assert!(danger_reason("rm -fR ../x").is_some());
        assert!(danger_reason("rm -rf \"$HOME/src\"").is_none());
        assert!(danger_reason("rm -rf /Users/someone/src").is_some());
        assert!(danger_reason("rm -rf ../sibling").is_some());
        assert!(danger_reason("rm -r /tmp/x").is_none());
        assert!(danger_reason("rm -f /tmp/x").is_none());
        assert!(danger_reason("rm -rf .").is_none());
        assert!(danger_reason("rm --recursive --force ./build").is_none());
        assert!(danger_reason("chmod -rf /tmp/x").is_none());
    }

    /// Given an unparsed segment (command substitution), when classified,
    /// then the segment text is still scanned for the definitive danger
    /// shapes — a substitution elsewhere in the command never hides an
    /// obvious `sudo` or disk-wiping head.
    #[test]
    fn should_still_report_an_obvious_danger_when_the_segment_carries_a_substitution() {
        assert_eq!(
            danger_reason("echo $(date) && sudo shutdown now"),
            Some("this command runs with elevated (sudo) privileges")
        );
        assert_eq!(
            danger_reason("mkfs.ext4 /dev/sdb1"),
            Some("this command can destroy data or take the machine down")
        );
        assert!(danger_reason("dd if=/dev/zero of=/dev/sda").is_some());
        assert!(danger_reason("sudo").is_none());
    }

    #[test]
    fn should_drop_a_cd_segment_in_the_middle_of_a_compound() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let ws = WorkspacePaths::new(root.path().into());
        assert_eq!(
            strip_resolved_dir_segments("git add . && cd src && make", &ws),
            "git add . && make"
        );
    }

    #[test]
    fn should_extract_the_target_of_a_builtin_cd_segment() {
        assert_eq!(
            extract_directory_switch("builtin cd src"),
            Some(PathBuf::from("src"))
        );
        assert_eq!(
            extract_directory_switch("command pushd -P \"a/b\""),
            Some(PathBuf::from("a/b"))
        );
        assert_eq!(extract_directory_switch("cd $HOME"), None);
        assert_eq!(extract_directory_switch("git status"), None);
    }

    /// Given a cd whose target is a quoted path with spaces, When the
    /// directory switch is extracted, Then the full target is returned
    /// (US-PG2 — the execution-directory review must see it).
    #[test]
    fn should_extract_a_quoted_target_with_spaces_when_extracting_a_directory_switch() {
        assert_eq!(
            extract_directory_switch(r#"cd "/tmp/my dir""#),
            Some(PathBuf::from("/tmp/my dir"))
        );
        assert_eq!(
            extract_directory_switch("chdir '/var/backup dir/x'"),
            Some(PathBuf::from("/var/backup dir/x"))
        );
        // Quoted metacharacters stay declined (expansion must not slip in).
        assert_eq!(extract_directory_switch(r#"cd "$HOME/x""#), None);
    }

    /// A Windows absolute `cd` target must be recognized — it is the whole
    /// point of the outside-directory review, and the Bash tool layer has no
    /// cwd validation of its own.
    ///
    /// The regression this pins: the metacharacter screen rejected every
    /// token containing a backslash, and on Windows every absolute path has
    /// one, so `cd C:\outside && ...` returned `None` and the ask never
    /// fired.
    #[test]
    #[cfg(windows)]
    fn should_extract_a_windows_path_target_of_a_cd_segment() {
        assert_eq!(
            extract_directory_switch(r"cd C:\Users\me\Desktop"),
            Some(PathBuf::from(r"C:\Users\me\Desktop"))
        );
        // The drive-less MSYS spelling is a plain token and stays recognized.
        assert_eq!(
            extract_directory_switch("cd /c/Users/me/Desktop"),
            Some(PathBuf::from("/c/Users/me/Desktop"))
        );
        // Shell expansion is still declined on Windows.
        assert_eq!(extract_directory_switch(r"cd C:\a\$b"), None);
    }

    /// On POSIX a backslash introduces an escape sequence, so the token is
    /// not a static target — that behavior is unchanged.
    #[test]
    #[cfg(unix)]
    fn should_decline_an_escaped_token_when_extracting_a_cd_segment() {
        assert_eq!(extract_directory_switch(r"cd a\ b"), None);
        assert_eq!(extract_directory_switch("cd /tmp/plain"), {
            Some(PathBuf::from("/tmp/plain"))
        });
    }

    #[test]
    fn should_drop_an_in_workspace_cd_segment_from_the_match_string() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("src")).unwrap();
        let ws = WorkspacePaths::new(root.path().into());
        assert_eq!(
            strip_resolved_dir_segments("cd src && git status", &ws),
            "git status"
        );
        // Outside / unresolvable switches stay as command segments.
        assert_eq!(
            strip_resolved_dir_segments("cd /etc && git status", &ws),
            "cd /etc && git status"
        );
        assert_eq!(strip_resolved_dir_segments("cd ~ && ls", &ws), "cd ~ && ls");
    }

    /// Given a command whose quoted text contains separators, When the
    /// command is split, Then the quoted text stays one segment and never
    /// becomes an independent command (US-PG1).
    #[test]
    fn should_not_split_separators_inside_quotes_when_segmenting() {
        assert_eq!(
            split_command_segments(r#"echo "x; rm -rf /""#),
            vec![CommandSegment::Resolved(r#"echo "x; rm -rf /""#.into())]
        );
        assert_eq!(
            split_command_segments("echo 'a && b'"),
            vec![CommandSegment::Resolved("echo 'a && b'".into())]
        );
        // Real dangerous commands with quoted separators keep matching deny.
        assert!(command_matches_pattern(r#"rm -rf "/tmp; x""#, "rm *"));
    }

    /// Given a command with a here-doc body, When the command is split, Then
    /// no body line becomes an independent command segment (US-PG1).
    #[test]
    fn should_not_split_lines_inside_a_heredoc_when_segmenting() {
        let cmd = "cat <<EOF > out\nsudo reboot\nrm -rf /\nEOF\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 1, "segments: {segments:?}");
        assert!(matches!(segments[0], CommandSegment::Resolved(_)));
    }

    /// Given a here-doc followed by a real command, When the command is
    /// split, Then the marker line and the following command are separate
    /// segments and an allow pattern for the head does not cover the tail
    /// (US-PG1 — the here-doc swallow must never merge the commands after
    /// the terminator line into the marker's segment).
    #[test]
    fn should_split_a_heredoc_marker_line_from_the_following_commands_when_segmenting() {
        let cmd = "cat <<EOF > cfg\nkey=1\nEOF\nrm -rf .\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 2, "segments: {segments:?}");
        assert!(
            !command_matches_pattern(cmd, "cat *"),
            "the head's allow pattern must not cover the command after the here-doc"
        );
    }

    /// Given a here-doc whose body carries dangerous-looking text, When the
    /// command is split, Then the body text appears in no segment — the
    /// here-doc body is invisible to segment-level judgments (PG-ADR-2).
    #[test]
    fn should_keep_a_heredoc_body_out_of_every_segment_when_segmenting() {
        let cmd = "cat <<EOF\nrm -rf /\nEOF\n";
        let segments = split_command_segments(cmd);
        assert!(!segments.is_empty(), "the marker line is a segment");
        for segment in &segments {
            if let CommandSegment::Resolved(text) = segment {
                assert!(!text.contains("rm -rf"), "body leaked into {text:?}");
            }
        }
    }

    /// Given a closing quote immediately followed by a separator, When the
    /// command is split, Then each side is its own segment (US-PG1 — pins
    /// the quote-then-separator boundary from merging into one segment and
    /// silently allowing the tail).
    #[test]
    fn should_split_after_a_closing_quote_at_a_separator_when_segmenting() {
        let segments = split_command_segments(r#"echo "a"; rm -rf /"#);
        assert_eq!(
            segments,
            vec![
                CommandSegment::Resolved(r#"echo "a""#.into()),
                CommandSegment::Resolved("rm -rf /".into())
            ]
        );
    }

    /// Given a `#` comment carrying a here-doc marker, When the command is
    /// split, Then the comment arms nothing and the following real commands
    /// stay their own segments (US-PG1).
    #[test]
    fn should_not_arm_a_heredoc_from_a_comment_when_segmenting() {
        let cmd = "git add -A # note <<X\nrm -rf .\nX\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 3, "segments: {segments:?}");
        assert!(
            segments.contains(&CommandSegment::Resolved("rm -rf .".into())),
            "the rm line must be its own segment: {segments:?}"
        );
        assert!(!command_matches_pattern(cmd, "git add *"));
    }

    /// Given a `<<<` here-string, When the command is split, Then the `<<<`
    /// never arms a here-doc and the following real commands stay their own
    /// segments (US-PG1).
    #[test]
    fn should_not_arm_a_heredoc_from_a_here_string_when_segmenting() {
        let cmd = "cat <<<y\nrm -rf .\ny\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 3, "segments: {segments:?}");
        assert!(
            segments.contains(&CommandSegment::Resolved("rm -rf .".into())),
            "the rm line must be its own segment: {segments:?}"
        );
        assert!(!command_matches_pattern(cmd, "cat *"));
    }

    /// Given a here-doc whose marker is space-separated from its delimiter
    /// (`cat << EOF`), When the command is split, Then the body is still
    /// skipped whole (US-PG1 b2).
    #[test]
    fn should_skip_heredoc_body_for_space_separated_marker_when_segmenting() {
        let cmd = "cat << EOF\nrm -rf /\nEOF\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 1, "segments: {segments:?}");

        let cmd = "cat <<- EOF\n\trm -rf /\n\tEOF\n";
        let segments = split_command_segments(cmd);
        assert_eq!(segments.len(), 1, "segments: {segments:?}");
    }

    /// Given a command with an escaped separator, When the command is
    /// split, Then the escaped separator does not split (US-PG1).
    #[test]
    fn should_not_split_an_escaped_separator_when_segmenting() {
        assert_eq!(split_command_segments(r"echo a\;b").len(), 1);
    }

    /// Given a command whose quote is never closed, When the command is
    /// split, Then the segment is unparsed and matches no rule (US-PG1
    /// conservative branch).
    #[test]
    fn should_treat_an_unclosed_quote_as_unmatched_when_segmenting() {
        assert_eq!(
            split_command_segments(r#"echo "unterminated"#),
            vec![CommandSegment::Unparsed]
        );
        assert!(!command_matches_pattern(r#"echo "unterminated"#, "echo *"));
    }

    /// Given a command whose danger text is only quoted output, When the
    /// danger hint runs, Then no danger is reported (US-PG1 false-positive
    /// removal).
    #[test]
    fn should_not_report_danger_for_quoted_text_when_classifying() {
        assert!(danger_reason(r#"echo "x; rm -rf /""#).is_none());
        assert!(danger_reason("cat <<EOF\nsudo reboot\nEOF\n").is_none());
    }
}
