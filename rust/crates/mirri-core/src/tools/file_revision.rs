//! Content revision (CAS) for file read/edit — SHA-256 over raw file bytes.

use sha2::{Digest, Sha256};

/// Lowercase hex SHA-256 of `content` (full file bytes as stored on disk).
pub fn content_revision_hex(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    hasher.finalize().iter().fold(String::new(), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// Hex-encode the digest from an incremental SHA-256 hasher (after all chunks).
///
/// The digest is hex-encoded directly — it is NOT re-hashed. Re-hashing
/// here would make the streaming (Read) revision `sha256(sha256(content))`
/// while the whole-buffer helpers produce `sha256(content)`, so a revision
/// copied from `read_meta` would never match Edit's CAS check.
pub fn finalize_sha256_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut acc, b| {
            use std::fmt::Write;
            let _ = write!(acc, "{b:02x}");
            acc
        })
}