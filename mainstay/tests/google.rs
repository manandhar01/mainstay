//! Tokens from Google: which are taken, and which aren't.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use mainstay::google::{Google, NotVerified, Person};
use mainstay_test::google::{self, JWKS};
use serde_json::{Value, json};

const CLIENT: &str = "test.apps.googleusercontent.com";

async fn verify(token: &str) -> Result<Person, NotVerified> {
    let google = Google::with_keys(CLIENT, JWKS).unwrap();
    google.verify(token).await
}

async fn person(claims: Value) -> Person {
    let who = verify(&google::token(CLIENT, claims)).await;
    who.unwrap_or_else(|e| panic!("{e}"))
}

#[tokio::test]
async fn a_valid_token_says_who_it_is() {
    let ram = person(json!({"email": " Ram@Gmail.com "})).await;
    assert_eq!(ram.sub, "1234567890");
    assert_eq!(ram.email, "ram@gmail.com");
    assert_eq!(ram.name.as_deref(), Some("Ram Shrestha"));
    assert!(ram.email_is_googles);

    let plain = json!({"iss": "accounts.google.com", "name": null, "email_verified": "true"});
    assert_eq!(person(plain).await.name, None);
}

#[tokio::test]
async fn whose_address_it_is() {
    for (email, workspace, googles) in [
        ("x@gmail.com", None, true),
        ("x@googlemail.com", None, true),
        ("x@outlook.com", None, false),
        ("x@firm.example", Some("firm.example"), true),
        ("x@Firm.example", Some("firm.Example"), true),
        ("x@firm.example", Some("other.example"), false),
        ("x@firm.example", Some(""), false),
        ("x@firm.example", None, false),
        ("x@notgmail.com", None, false),
        ("x@gmail.com.evil.example", None, false),
        ("gmail.com", None, false),
    ] {
        let who = person(json!({"email": email, "hd": workspace})).await;
        assert_eq!(who.email_is_googles, googles, "{email} {workspace:?}");
    }
}

fn signed(header: Header, claims: &Value) -> String {
    let der = include_bytes!("../../mainstay-test/src/google_test_key.der");
    encode(&header, claims, &EncodingKey::from_rsa_der(der)).unwrap()
}

fn part(json: Value) -> String {
    URL_SAFE_NO_PAD.encode(json.to_string())
}

#[tokio::test]
async fn what_is_refused() {
    let good = google::token(CLIENT, json!({}));
    let claims = google::claims(CLIENT, json!({}));
    let mut refused = vec![
        ("empty", String::new()),
        ("no token", "zebra".into()),
        ("three parts", "a.b.c".into()),
        ("long", "zebra.".repeat(200_000)),
        ("another app's", google::token("other-app", json!({}))),
    ];
    for (what, over) in [
        ("another issuer", json!({"iss": "https://zebra.example"})),
        ("no issuer", json!({"iss": null})),
        ("no audience", json!({"aud": null})),
        (
            "expired",
            json!({"exp": claims["iat"].as_u64().unwrap() - 120}),
        ),
        ("no end", json!({"exp": null})),
        ("no id", json!({"sub": null})),
        ("empty id", json!({"sub": ""})),
        ("an id that is a number", json!({"sub": 5})),
        ("no email", json!({"email": null})),
        ("an empty email", json!({"email": " "})),
        ("not verified", json!({"email_verified": false})),
        ("not verified, as text", json!({"email_verified": "false"})),
        ("nothing on that", json!({"email_verified": null})),
    ] {
        refused.push((what, google::token(CLIENT, over)));
    }
    // The signature is of other contents.
    let parts: Vec<&str> = good.split('.').collect();
    let other = part(google::claims(CLIENT, json!({"sub": "zebra"})));
    refused.push(("changed", format!("{}.{other}.{}", parts[0], parts[2])));
    refused.push(("no signature", format!("{}.{}.", parts[0], parts[1])));
    let unsigned = part(json!({"alg": "none", "typ": "JWT", "kid": "test-key"}));
    refused.push(("alg none", format!("{unsigned}.{}.", parts[1])));
    // Signed with what everybody knows, as if that were a secret.
    let mut shared = Header::new(Algorithm::HS256);
    shared.kid = Some("test-key".into());
    let secret = EncodingKey::from_secret(JWKS.as_bytes()).unwrap();
    refused.push(("HS256", encode(&shared, &claims, &secret).unwrap()));
    refused.push(("no key id", signed(Header::new(Algorithm::RS256), &claims)));
    let mut unknown = Header::new(Algorithm::RS256);
    unknown.kid = Some("zebra".into());
    refused.push(("another key id", signed(unknown, &claims)));
    let mut stronger = Header::new(Algorithm::RS512);
    stronger.kid = Some("test-key".into());
    refused.push(("RS512", signed(stronger, &claims)));

    for (what, token) in refused {
        match verify(&token).await {
            Err(e @ NotVerified::Refused(_)) => {
                let said = format!("{e} {e:?}");
                for private in ["zebra", "ram@", "1234567890", CLIENT] {
                    assert!(!said.contains(private), "{what}: {said}");
                }
            }
            Err(NotVerified::NoKeys) => panic!("{what}: no keys"),
            Ok(_) => panic!("{what} was taken"),
        }
    }
    let long = verify(&"a".repeat(20_000)).await.err();
    assert_eq!(long, Some(NotVerified::Refused("it is too long")));
    assert!(verify(&good).await.is_ok());
}

#[test]
fn an_empty_client_id_is_none() {
    assert!(Google::new("").is_none());
    assert!(Google::new("  ").is_none());
    assert_eq!(Google::new(" id ").unwrap().client_id(), "id");
}
