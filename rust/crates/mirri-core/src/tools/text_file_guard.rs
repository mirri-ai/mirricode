//! Shared refusal rules for UTF-8 text tools (Read, StrReplace).
//!
//! Binary content (NUL bytes or invalid UTF-8) must not be edited in place.

/// If `content` contains NUL bytes, return a user-facing refusal message aligned
/// with Read (`… refused 'path': file contains NUL bytes (binary content)`).
pub fn refuse_nul_in_text(tool: &str, path: &str, content: &str) -> Option<String> {
    if content.contains('\0') {
        Some(format!(
            "{tool} refused '{path}': file contains NUL bytes (binary content)"
        ))
    } else {
        None
    }
}

/// Scan raw bytes for NUL or invalid UTF-8 before treating a file as text.
pub fn refuse_binary_bytes(tool: &str, path: &str, bytes: &[u8]) -> Option<String> {
    if bytes.contains(&0) {
        return Some(format!(
            "{tool} refused '{path}': file contains NUL bytes (binary content)"
        ));
    }
    if std::str::from_utf8(bytes).is_err() {
        return Some(format!(
            "{tool} refused '{path}': content is not valid UTF-8 (binary content)"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    // layer: T0
    use super::*;

    #[test]
    fn should_refuse_when_text_contains_a_nul_byte() {
        let msg = refuse_nul_in_text("StrReplace", "bin.dat", "a\0b")
            .expect("NUL must be refused");
        assert!(msg.contains("refused 'bin.dat'"));
        assert!(msg.contains("NUL bytes"));
    }

    #[test]
    fn should_allow_plain_utf8_text_without_nul() {
        assert!(refuse_nul_in_text("StrReplace", "ok.txt", "hello").is_none());
    }

    #[test]
    fn should_refuse_bytes_when_buffer_contains_nul() {
        let msg = refuse_binary_bytes("StrReplace", "f", b"a\0b").expect("NUL");
        assert!(msg.contains("NUL bytes"));
    }

    #[test]
    fn should_refuse_bytes_when_buffer_is_not_valid_utf8() {
        let msg = refuse_binary_bytes("StrReplace", "f", &[0xFF, 0xFE])
            .expect("invalid UTF-8");
        assert!(msg.contains("not valid UTF-8"));
    }
}