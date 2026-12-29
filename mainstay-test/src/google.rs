//! Tokens as Google gives them after somebody signed in, signed with a key made for tests.
//!
//! The app checks them with `mainstay::google::Google::with_keys(client_id, JWKS)`.

use std::time::{SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};

/// The public half of the key, as Google publishes its own.
pub const JWKS: &str = r#"{"keys":[{"kty":"RSA","alg":"RS256","use":"sig","kid":"test-key","e":"AQAB","n":"vAHauC0jQSQc64OGX-sIQHBhRFA-m0FFqDkhYOMrrh05qPDq8bpsMaTgBn4GzbTWid_RUEbulVgHetwradNl9edrmboxk2C9o2wcNq5Rlidy0HLEp3eBBxpNICNByjR4a5kEgHsoiiirDLlJMLvZnv9SPF2kQ3zsf3uNfLePuUdUfe86OoYo4Behe4nYZVLdVc0U-KpoKgmD36gQaV4QggBTlhjCZqXypbHTi0VcQFbPjqZC9jtRCO_fs8wxU1Lw5RH-fjAhb7fzjgva0cDVFNUfbNlfZUFbld7yOqyuJmoe8i3iYkB4vQ7v7JV_Fn4K8KE-nKKB-_1FCmrAiB7Utw"}]}"#;

/// The usual claims of a token for `client_id`, that Ram signed in just now, with `claims` over
/// them. A claim that is null there is left out.
pub fn claims(client_id: &str, claims: Value) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs();
    let mut all = json!({
        "iss": "https://accounts.google.com",
        "aud": client_id,
        "azp": client_id,
        "sub": "1234567890",
        "email": "ram@gmail.com",
        "email_verified": true,
        "name": "Ram Shrestha",
        "iat": now,
        "exp": now + 3600,
    });
    let over = claims.as_object().expect("claims are an object");
    for (name, value) in over {
        all[name] = value.clone();
    }
    let all_claims = all.as_object_mut().expect("an object");
    all_claims.retain(|_, value| !value.is_null());
    all
}

/// A token with [`claims`].
pub fn token(client_id: &str, over: Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-key".into());
    let key = EncodingKey::from_rsa_der(include_bytes!("google_test_key.der"));
    encode(&header, &claims(client_id, over), &key).expect("signing a token")
}
