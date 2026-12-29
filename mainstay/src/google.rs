//! Who signed in with Google.
//!
//! A web page sends the person to Google, which sends them back with a token that it has signed.
//! The page gives that to the app, and [`Google::verify`] checks it: that Google signed it, for this
//! app, not long ago, and that it knows the person's address. No secret is needed, only the client
//! id that the app has at Google.
//!
//! What the app must see to:
//!
//! - It finds an account by [`Person::sub`]. An address can change, and can pass to somebody else.
//! - It connects an account by the address alone only if the account's own is confirmed **and**
//!   [`Person::email_is_googles`]. Otherwise the person signs in another way first.
//! - The page makes up a `state` and a `nonce` for each trip and checks them on the way back.
//!   Without that, somebody could be signed in to another person's account without noticing.
//!
//! An app that names `jsonwebtoken` 12 itself must not turn on its feature `aws_lc_rs`: with two ways
//! to check a signature, it panics.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    errors::{Error as JwtError, ErrorKind},
    jwk::{Jwk, JwkSet},
};
use rustls::{ClientConfig, RootCertStore, crypto::ring};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};

const KEYS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];
/// How long Google's keys are kept when the answer doesn't say.
const KEEP_KEYS: Duration = Duration::from_secs(3600);
/// Google is asked at most this often, whatever tokens arrive: anybody can name a key that
/// doesn't exist.
const ASK_EVERY: Duration = Duration::from_secs(60);
const LARGEST_ANSWER: usize = 1024 * 1024;
/// Google's have about 1 KB.
const LONGEST_TOKEN: usize = 16 * 1024;

/// Checks Google's tokens for one app. Keep one for the whole program: it remembers Google's keys.
pub struct Google {
    client_id: String,
    keys: Keys,
}

/// Who signed in. It has no `Debug`, so that it doesn't end up in a log.
pub struct Person {
    /// Google's id for the account. It never changes and is never given to another.
    pub sub: String,
    /// Lowercase. Google has checked at some time that it is this person's.
    pub email: String,
    /// Whether Google runs this address: `@gmail.com`, or the domain of a Workspace, where it is
    /// whoever the domain's owner gives it to. Any other, Google checked once, and it may be
    /// somebody else's by now.
    pub email_is_googles: bool,
    pub name: Option<String>,
}

/// Why nobody signed in. The words are fixed ones, safe for a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NotVerified {
    /// The token isn't good. The reason is for the log; the person only needs to try again.
    #[error("a token from Google was refused: {0}")]
    Refused(&'static str),
    /// Google's keys couldn't be fetched, so nothing is known about the token.
    #[error("no keys from Google")]
    NoKeys,
}

enum Keys {
    Fixed(JwkSet),
    Fetched(Arc<Fetched>),
}

struct Fetched {
    url: String,
    ask_every: Duration,
    http: reqwest::Client,
    known: RwLock<Known>,
    /// Whether or not there was an answer.
    asked_at: Mutex<Option<Instant>>,
}

#[derive(Default)]
struct Known {
    keys: Option<JwkSet>,
    fresh_until: Option<Instant>,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: Option<String>,
    /// A bool, though some tokens have the text "true".
    email_verified: Option<Value>,
    /// The domain of a Workspace.
    hd: Option<String>,
    name: Option<String>,
}

impl Google {
    /// `None` for an empty client id: signing in with Google is off. Google's keys are fetched when
    /// they are first needed.
    pub fn new(client_id: &str) -> Option<Self> {
        Self::fetching(client_id, KEYS_URL, ASK_EVERY)
    }

    fn fetching(client_id: &str, url: &str, ask_every: Duration) -> Option<Self> {
        let client_id = client_id.trim();
        if client_id.is_empty() {
            return None;
        }
        Some(Self {
            client_id: client_id.into(),
            keys: Keys::Fetched(Arc::new(Fetched {
                url: url.into(),
                ask_every,
                http: http_client(),
                known: RwLock::default(),
                asked_at: Mutex::default(),
            })),
        })
    }

    /// With these keys and no others, for an app's tests: `mainstay_test::google::JWKS`.
    pub fn with_keys(client_id: &str, jwks: &str) -> serde_json::Result<Self> {
        Ok(Self {
            client_id: client_id.into(),
            keys: Keys::Fixed(serde_json::from_str(jwks)?),
        })
    }

    /// For the web page. It isn't secret.
    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Checks a token and says whose it is.
    pub async fn verify(&self, token: &str) -> Result<Person, NotVerified> {
        if token.len() > LONGEST_TOKEN {
            return Err(NotVerified::Refused("it is too long"));
        }
        let header = decode_header(token).map_err(refused)?;
        let kid = header.kid.ok_or(NotVerified::Refused("it names no key"))?;
        let key = match &self.keys {
            Keys::Fixed(keys) => keys.find(&kid).cloned(),
            Keys::Fetched(keys) => keys.find(&kid).await?,
        };
        let key = key.ok_or(NotVerified::Refused("it names an unknown key"))?;
        let key = DecodingKey::from_jwk(&key).map_err(refused)?;

        // This algorithm, whatever the token says about itself.
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_audience(&[&self.client_id]);
        rules.set_issuer(&ISSUERS);
        rules.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        rules.leeway = 60;
        let claims = decode::<Claims>(token, &key, &rules)
            .map_err(refused)?
            .claims;

        if claims.sub.is_empty() {
            return Err(NotVerified::Refused("it has no id"));
        }
        let verified = match &claims.email_verified {
            Some(Value::Bool(verified)) => *verified,
            Some(Value::String(verified)) => verified == "true",
            _ => false,
        };
        let email = claims.email.unwrap_or_default().trim().to_lowercase();
        if email.is_empty() || !verified {
            return Err(NotVerified::Refused("it has no verified email"));
        }
        Ok(Person {
            email_is_googles: is_googles(&email, claims.hd.as_deref()),
            sub: claims.sub,
            email,
            name: claims.name,
        })
    }
}

fn is_googles(email: &str, workspace: Option<&str>) -> bool {
    let Some((_, domain)) = email.rsplit_once('@') else {
        return false;
    };
    matches!(domain, "gmail.com" | "googlemail.com")
        || workspace.is_some_and(|w| !w.is_empty() && w.to_lowercase() == domain)
}

impl Fetched {
    /// Google changes its keys now and then: they are fetched again when their time is over, and
    /// when a token names one that isn't known. If that fails, those from before go on working.
    async fn find(self: &Arc<Self>, kid: &str) -> Result<Option<Jwk>, NotVerified> {
        {
            let known = self.known.read().await;
            if known.fresh_until.is_some_and(|t| Instant::now() < t)
                && let Some(key) = known.keys.as_ref().and_then(|keys| keys.find(kid))
            {
                return Ok(Some(key.clone()));
            }
        }
        // On its own: a visitor who hangs up would stop it halfway, and it counts as asked.
        let asking = self.clone();
        if tokio::spawn(async move { asking.ask().await })
            .await
            .is_err()
        {
            tracing::error!("fetching Google's keys broke off");
        }
        match &self.known.read().await.keys {
            Some(keys) => Ok(keys.find(kid).cloned()),
            None => Err(NotVerified::NoKeys),
        }
    }

    /// Fetches the keys, unless that was done a short time ago.
    async fn ask(&self) {
        // Held during the fetch, so those who come meanwhile wait for the same answer.
        let mut asked_at = self.asked_at.lock().await;
        if asked_at.is_some_and(|t| t.elapsed() < self.ask_every) {
            return;
        }
        *asked_at = Some(Instant::now());
        match self.fetch().await {
            Ok((keys, fresh_for)) => {
                *self.known.write().await = Known {
                    keys: Some(keys),
                    fresh_until: Instant::now().checked_add(fresh_for),
                };
            }
            Err(why) => tracing::warn!(why, "Google's keys couldn't be fetched"),
        }
    }

    async fn fetch(&self) -> Result<(JwkSet, Duration), &'static str> {
        let mut answer = self.http.get(&self.url).send().await.map_err(|e| {
            if e.is_timeout() {
                "no answer in time"
            } else {
                "no connection"
            }
        })?;
        if !answer.status().is_success() {
            return Err("the answer was an error");
        }
        let fresh_for = answer
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok())
            .and_then(max_age)
            .unwrap_or(KEEP_KEYS);
        let mut body = Vec::new();
        while let Some(part) = answer.chunk().await.map_err(|_| "the answer was cut off")? {
            if body.len() + part.len() > LARGEST_ANSWER {
                return Err("the answer was too large");
            }
            body.extend_from_slice(&part);
        }
        let keys: JwkSet = serde_json::from_slice(&body).map_err(|_| "the answer had no keys")?;
        if keys.keys.is_empty() {
            return Err("the answer had no keys");
        }
        Ok((keys, fresh_for))
    }
}

fn max_age(cache_control: &str) -> Option<Duration> {
    cache_control.split(',').find_map(|part| {
        let seconds = part.trim().strip_prefix("max-age=")?.parse().ok()?;
        Some(Duration::from_secs(seconds))
    })
}

/// With a way to do TLS of its own, so the app needn't have chosen one for the whole program.
fn http_client() -> reqwest::Client {
    // Deprecated only for its lack of a post-quantum key exchange; the other choice needs a C
    // compiler for every build.
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let roots = RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.into(),
    };
    let tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring knows the usual versions of TLS")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("nothing here depends on the settings")
}

/// Fixed words: the error's own can quote a claim, such as the name.
fn refused(error: JwtError) -> NotVerified {
    NotVerified::Refused(match error.kind() {
        ErrorKind::ExpiredSignature => "it is too old",
        ErrorKind::ImmatureSignature => "it isn't valid yet",
        ErrorKind::InvalidAudience => "it is for another app",
        ErrorKind::InvalidIssuer => "it isn't from Google",
        ErrorKind::InvalidSignature => "the signature is wrong",
        ErrorKind::InvalidAlgorithm
        | ErrorKind::InvalidAlgorithmName
        | ErrorKind::UnsupportedAlgorithm => "it is signed in another way",
        ErrorKind::MissingRequiredClaim(_) | ErrorKind::InvalidClaimFormat(_) => {
            "a claim is missing or wrong"
        }
        _ => "it can't be read",
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    use axum::{
        Router,
        http::StatusCode,
        response::{IntoResponse, Redirect},
        routing::get,
    };
    use mainstay_test::google::{JWKS, token};
    use serde_json::json;
    use tokio::{net::TcpListener, task::JoinSet};

    use super::*;

    const CLIENT: &str = "test.apps.googleusercontent.com";
    const MINUTE: Duration = Duration::from_secs(60);

    /// Stands in for Google's address of the keys.
    #[derive(Default)]
    struct Server {
        asked: AtomicUsize,
        failing: AtomicBool,
        slow: AtomicBool,
    }

    /// `path`: `/<max-age>`, or one of the bad answers.
    async fn start(path: &str, ask_every: Duration) -> (Arc<Server>, Google) {
        let server = Arc::new(Server::default());
        let state = server.clone();
        let keys = get(
            move |axum::extract::Path(max_age): axum::extract::Path<String>| {
                let state = state.clone();
                async move {
                    state.asked.fetch_add(1, SeqCst);
                    if state.slow.load(SeqCst) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    if state.failing.load(SeqCst) {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    match max_age.as_str() {
                        "large" => " ".repeat(LARGEST_ANSWER + 1).into_response(),
                        "empty" => r#"{"keys":[]}"#.into_response(),
                        "text" => "zebra".into_response(),
                        "moved" => Redirect::temporary("/3600").into_response(),
                        age => {
                            let age = format!("public, max-age={age}, must-revalidate");
                            ([("cache-control", age)], JWKS).into_response()
                        }
                    }
                }
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}{path}", listener.local_addr().unwrap());
        let app = Router::new().route("/{age}", keys);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let google = Google::fetching(CLIENT, &url, ask_every).unwrap();
        (server, google)
    }

    async fn error(google: &Google, token: &str) -> NotVerified {
        google.verify(token).await.err().expect("refused")
    }

    /// The good one, but it names a key that doesn't exist.
    fn made_up(kid: &str) -> String {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let good = token(CLIENT, json!({}));
        let (_, rest) = good.split_once('.').unwrap();
        let header = json!({"alg": "RS256", "kid": kid}).to_string();
        format!("{}.{rest}", URL_SAFE_NO_PAD.encode(header))
    }

    #[tokio::test]
    async fn the_keys_are_kept_as_long_as_the_answer_says() {
        let good = token(CLIENT, json!({}));
        let (server, google) = start("/3600", Duration::ZERO).await;
        for _ in 0..3 {
            assert!(google.verify(&good).await.is_ok());
        }
        assert_eq!(server.asked.load(SeqCst), 1);

        let (server, google) = start("/0", Duration::ZERO).await;
        for _ in 0..3 {
            assert!(google.verify(&good).await.is_ok());
        }
        assert_eq!(server.asked.load(SeqCst), 3);
    }

    #[tokio::test]
    async fn made_up_keys_dont_ask_each_time() {
        let (server, google) = start("/3600", MINUTE).await;
        for kid in ["one", "two", "three"] {
            let unknown = NotVerified::Refused("it names an unknown key");
            assert_eq!(error(&google, &made_up(kid)).await, unknown);
        }
        assert!(google.verify(&token(CLIENT, json!({}))).await.is_ok());
        assert_eq!(server.asked.load(SeqCst), 1);
    }

    /// Google may have a new key.
    #[tokio::test]
    async fn an_unknown_key_asks_again_after_a_while() {
        let (server, google) = start("/3600", Duration::ZERO).await;
        assert!(google.verify(&token(CLIENT, json!({}))).await.is_ok());
        error(&google, &made_up("new")).await;
        assert_eq!(server.asked.load(SeqCst), 2);
    }

    #[tokio::test]
    async fn known_keys_go_on_when_google_is_away() {
        let good = token(CLIENT, json!({}));
        let (server, google) = start("/0", Duration::ZERO).await;
        assert!(google.verify(&good).await.is_ok());
        server.failing.store(true, SeqCst);
        assert!(google.verify(&good).await.is_ok());
        assert_eq!(server.asked.load(SeqCst), 2);
    }

    #[tokio::test]
    async fn without_any_keys_it_says_so() {
        let good = token(CLIENT, json!({}));
        for path in ["/large", "/empty", "/text", "/moved"] {
            let (server, google) = start(path, MINUTE).await;
            for _ in 0..2 {
                assert_eq!(error(&google, &good).await, NotVerified::NoKeys, "{path}");
            }
            assert_eq!(server.asked.load(SeqCst), 1, "{path}");
        }
        // Nobody listens there.
        let google = Google::fetching(CLIENT, "http://127.0.0.1:1/", MINUTE).unwrap();
        assert_eq!(error(&google, &good).await, NotVerified::NoKeys);
    }

    #[tokio::test]
    async fn many_at_once_ask_once() {
        let (server, google) = start("/3600", MINUTE).await;
        let google = Arc::new(google);
        let mut all = JoinSet::new();
        for _ in 0..20 {
            let google = google.clone();
            all.spawn(async move { google.verify(&token(CLIENT, json!({}))).await.is_ok() });
        }
        assert!(all.join_all().await.into_iter().all(|ok| ok));
        assert_eq!(server.asked.load(SeqCst), 1);
    }

    /// The web server drops a request whose visitor hangs up.
    #[tokio::test]
    async fn a_visitor_who_hangs_up_doesnt_stop_the_keys() {
        let good = token(CLIENT, json!({}));
        let (server, google) = start("/3600", MINUTE).await;
        server.slow.store(true, SeqCst);
        let hung_up = tokio::time::timeout(Duration::from_millis(200), google.verify(&good)).await;
        assert!(hung_up.is_err());
        assert!(google.verify(&good).await.is_ok());
        assert_eq!(server.asked.load(SeqCst), 1);
    }

    #[tokio::test]
    async fn a_slow_answer_holds_up_nobody_whose_key_is_known() {
        let good = token(CLIENT, json!({}));
        let (server, google) = start("/3600", Duration::ZERO).await;
        assert!(google.verify(&good).await.is_ok());
        server.slow.store(true, SeqCst);
        let google = Arc::new(google);
        let asking = google.clone();
        let made_up = tokio::spawn(async move { error(&asking, &made_up("new")).await });
        while server.asked.load(SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let known = tokio::time::timeout(Duration::from_millis(500), google.verify(&good)).await;
        assert!(known.expect("held up").is_ok());
        made_up.await.unwrap();
    }

    #[test]
    fn how_long_an_answer_is_good() {
        let hour = Some(Duration::from_secs(3600));
        assert_eq!(max_age("max-age=3600"), hour);
        assert_eq!(max_age("public, max-age=3600, must-revalidate"), hour);
        for none in ["", "no-store", "max-age=", "max-age=-1", "s-maxage=5"] {
            assert_eq!(max_age(none), None, "{none}");
        }
    }

    /// Asks Google itself, so only by hand: `cargo test --all-features -- --ignored google`.
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn googles_own_keys_can_be_read() {
        let google = Google::new(CLIENT).unwrap();
        let unknown = NotVerified::Refused("it names an unknown key");
        assert_eq!(error(&google, &made_up("made-up")).await, unknown);
    }
}
