//! Actionable user-visible messages for filesystem read/stat failures (`Read`
//! `stat`/`read_bytes_range` and `StrReplace` `read_text`; any `anyhow` chain
//! that carries `io::Error`).

use std::io::ErrorKind;

/// Map a `read_text` (or similar) failure to a message that states the likely
/// next step (missing file vs directory vs permissions), not only a generic
/// read failure wrapper.
pub fn read_text_failure(tool: &str, path: &str, error: &anyhow::Error) -> String {
    let Some(kind) = io_error_kind(error) else {
        return format!("{tool} failed to read '{path}': {error}");
    };
    match kind {
        ErrorKind::NotFound => format!("{tool} failed: file '{path}' does not exist"),
        ErrorKind::PermissionDenied => {
            format!("{tool} failed: permission denied reading '{path}'")
        }
        ErrorKind::IsADirectory => format!("{tool} failed: '{path}' is a directory, not a file"),
        ErrorKind::InvalidData => format!(
            "{tool} failed: '{path}' is not valid UTF-8 text (treat as binary; do not StrReplace)"
        ),
        _ => format!("{tool} failed to read '{path}': {error}"),
    }
}

fn io_error_kind(error: &anyhow::Error) -> Option<ErrorKind> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<std::io::Error>().map(|io| io.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn should_state_that_the_file_is_missing_when_read_fails_with_not_found() {
        let err = anyhow::Error::from(io::Error::from(ErrorKind::NotFound));
        let msg = read_text_failure("StrReplace", "src/a.rs", &err);
        assert!(msg.contains("does not exist"), "{msg}");
        assert!(!msg.contains("failed to read text from"));
    }

    #[test]
    fn should_state_that_the_path_is_a_directory_when_read_fails_with_is_a_directory() {
        let err = anyhow::Error::from(io::Error::from(ErrorKind::IsADirectory));
        let msg = read_text_failure("StrReplace", "src", &err);
        assert!(msg.contains("is a directory"), "{msg}");
    }

    #[test]
    fn should_state_permission_denied_when_read_fails_without_access() {
        let err = anyhow::Error::from(io::Error::from(ErrorKind::PermissionDenied));
        let msg = read_text_failure("StrReplace", "secret.txt", &err);
        assert!(msg.contains("permission denied"), "{msg}");
    }

    #[test]
    fn should_preserve_wrapped_io_kind_when_anyhow_context_is_added() {
        let err = anyhow::Error::from(io::Error::from(ErrorKind::NotFound))
            .context("failed to read text from src/a.rs");
        let msg = read_text_failure("Read", "src/a.rs", &err);
        assert!(msg.contains("does not exist"), "{msg}");
    }

    #[test]
    fn should_fall_back_to_the_full_error_when_there_is_no_io_error_in_the_chain() {
        let err = anyhow::anyhow!("synthetic backend failure");
        let msg = read_text_failure("StrReplace", "a.rs", &err);
        assert!(msg.contains("failed to read 'a.rs'"));
        assert!(msg.contains("synthetic backend failure"));
    }
}