//! Random tokens for sessions, keys and links. The holder gets the token; the database
//! keeps only its hash, so a leaked database opens nothing.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};

/// 32 random bytes, safe in a URL and a cookie.
pub fn generate() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// [`generate`] after a fixed prefix, so a leaked token can be recognised.
pub fn generate_with_prefix(prefix: &str) -> String {
    format!("{prefix}{}", generate())
}

/// What to store and look up. Plain SHA-256 is enough: a random token can't be guessed,
/// unlike a password.
pub fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// [`hash`] as text.
pub fn hash_hex(token: &str) -> String {
    hex::encode(hash(token))
}

/// The last 4 characters, to tell tokens apart in a list. Empty for one so short that
/// they would give half of it away.
pub fn hint(token: &str) -> String {
    let count = token.chars().count();
    if count < 8 {
        return String::new();
    }
    token.chars().skip(count - 4).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_long_and_differ() {
        assert_eq!(generate().len(), 43);
        assert_ne!(generate(), generate());
    }

    #[test]
    fn prefix_comes_first() {
        let token = generate_with_prefix("abc_");
        assert!(token.starts_with("abc_"));
        assert_eq!(token.len(), 47);
    }

    #[test]
    fn hash_is_sha256() {
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(hash_hex("abc"), hex);
        assert_eq!(hex::encode(hash("abc")), hex);
    }

    #[test]
    fn hint_never_shows_a_short_token() {
        assert_eq!(hint("abcdefgh"), "efgh");
        assert_eq!(hint("ab"), "");
        assert_eq!(hint("नमस्तेनमस्ते").chars().count(), 4);
    }
}
