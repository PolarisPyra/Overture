//! Random identifiers and tokens.

// Rust guideline compliant 2026-10-09

use std::{
    hash::{BuildHasher, RandomState},
    time::{SystemTime, UNIX_EPOCH},
};

/// `bytes` random bytes as lowercase hex, from the OS random source.
///
/// Should the OS source fail, which only happens on badly broken systems, the
/// bytes come from std's `RandomState`, itself keyed from OS randomness at first
/// use, mixed with the current time.
pub(crate) fn token(bytes: usize) -> String {
    let mut buffer = vec![0_u8; bytes];
    if getrandom::fill(&mut buffer).is_err() {
        let state = RandomState::new();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        for (index, chunk) in buffer.chunks_mut(8).enumerate() {
            let value = state.hash_one((now, index));
            for (byte, source) in chunk.iter_mut().zip(value.to_le_bytes()) {
                *byte = source;
            }
        }
    }
    hex(&buffer)
}

/// Lowercase hex of `bytes`.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // Writing to a String cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Compares secrets without revealing through timing where they differ.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0_u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_requested_length_and_differ() {
        let a = token(16);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, token(16));
        assert_eq!(hex(&[0, 0xab]), "00ab");
    }

    #[test]
    fn constant_time_comparison() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
