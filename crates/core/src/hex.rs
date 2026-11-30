//! Lowercase hexadecimal rendering of digest bytes.
//!
//! `sha2` 0.11 (`digest` 0.11) no longer implements `LowerHex` for the hasher
//! output, so `format!("{:x}", hasher.finalize())` does not compile. This helper
//! reproduces exactly that rendering (two lowercase hex digits per byte, no
//! prefix, no separators) so every digest string the crate emits is unchanged.

use std::fmt::Write as _;

/// Render `bytes` as lowercase hex, two digits per byte (64 chars for SHA-256).
pub(crate) fn lower_hex(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::lower_hex;
    use sha2::{Digest, Sha256, Sha512};

    #[test]
    fn renders_lowercase_zero_padded_hex() {
        assert_eq!(lower_hex([0x00, 0x0a, 0xff, 0xAB]), "000affab");
        assert_eq!(lower_hex([]), "");
    }

    #[test]
    fn sha256_known_answers() {
        assert_eq!(
            lower_hex(Sha256::digest(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            lower_hex(Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha512_known_answer() {
        assert_eq!(
            lower_hex(Sha512::digest(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }
}
