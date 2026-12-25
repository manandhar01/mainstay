//! The web app's files and the security headers, through a router.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    routing::get,
};
use http_body_util::BodyExt;
use mainstay::{
    error::Error,
    web::{Headers, spa},
};
use tower::ServiceExt;

const INDEX: &str = r#"<!doctype html><html><head><script>var a = 1;</script>
<script type="module" src="/assets/app-abc.js"></script></head><body>app</body></html>"#;
/// SHA-256 of `var a = 1;`.
const HASH: &str = "'sha256-+dZ6udsWxNVoGfScAq7t5IIF5UJb4F6RhjbN6oe1p4w='";

fn site() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), INDEX).unwrap();
    std::fs::create_dir(dir.path().join("assets")).unwrap();
    std::fs::write(dir.path().join("assets/app-abc.js"), "run()").unwrap();
    std::fs::write(dir.path().join("sw.js"), "worker()").unwrap();
    dir
}

async fn fetch(app: &Router, uri: &str) -> (StatusCode, HeaderMap, String) {
    let req = Request::get(uri).body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).into())
}

#[tokio::test]
async fn hashed_files_are_kept_and_the_rest_checked() {
    let dir = site();
    let app = Router::new().fallback_service(spa(dir.path()).unwrap().router);

    let (status, headers, body) = fetch(&app, "/assets/app-abc.js").await;
    assert_eq!((status.as_u16(), body.as_str()), (200, "run()"));
    assert_eq!(
        headers["cache-control"],
        "public, max-age=31536000, immutable"
    );

    for page in ["/", "/any/page", "/index.html"] {
        let (status, headers, body) = fetch(&app, page).await;
        assert_eq!((status.as_u16(), body.as_str()), (200, INDEX), "{page}");
        assert_eq!(headers["cache-control"], "no-cache", "{page}");
    }
    let (_, headers, body) = fetch(&app, "/sw.js").await;
    assert_eq!(
        (&headers["cache-control"], body.as_str()),
        (&"no-cache".parse().unwrap(), "worker()")
    );
}

/// A page left open across a deploy asks for files that are gone.
#[tokio::test]
async fn a_missing_hashed_file_is_not_the_index() {
    let dir = site();
    std::fs::write(dir.path().join("secret.txt"), "hidden").unwrap();
    let app = Router::new().fallback_service(spa(&dir.path().join(".")).unwrap().router);
    for uri in [
        "/assets/gone.js",
        "/assets/",
        "/assets",
        "/assets/..%2fsecret.txt",
        "/assets/%2e%2e/secret.txt",
    ] {
        let (status, headers, body) = fetch(&app, uri).await;
        assert_eq!(status.as_u16(), 404, "{uri}");
        assert!(!body.contains("app") && !body.contains("hidden"), "{uri}");
        assert_eq!(headers["cache-control"], "no-cache", "{uri}");
    }
}

#[test]
fn no_index_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(spa(dir.path()).is_err());
}

#[tokio::test]
async fn policy_allows_only_the_app_and_what_is_added() {
    let dir = site();
    let hashes = spa(dir.path()).unwrap().script_hashes;
    assert_eq!(hashes, [HASH]);
    let policy = async |h: Headers| {
        let app = h.apply(Router::new().route("/", get(|| async {})));
        fetch(&app, "/").await.1["content-security-policy"]
            .to_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        policy(Headers::new().script_hashes(&hashes)).await,
        format!(
            "default-src 'self'; script-src 'self' {HASH}; style-src 'self' 'unsafe-inline'; \
             img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; \
             frame-src 'self' blob:; worker-src 'self'; manifest-src 'self'; object-src 'none'; \
             base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
        )
    );
    let p = policy(
        Headers::new()
            .script("https://a.example")
            .connect("https://b.example"),
    )
    .await;
    assert!(p.contains("script-src 'self' https://a.example;"), "{p}");
    assert!(p.contains("connect-src 'self' https://b.example;"), "{p}");
    assert_eq!(p.matches("a.example").count(), 1);
}

#[tokio::test]
async fn every_answer_has_the_headers() {
    let router = || {
        Router::new()
            .route("/", get(|| async {}))
            .route(
                "/own",
                get(|| async { [("x-frame-options", "SAMEORIGIN")] }),
            )
            .route("/fails", get(|| async { Error::Unauthorized }))
    };
    let app = Headers::new().apply(router());
    for uri in ["/", "/fails", "/nowhere"] {
        let (_, headers, _) = fetch(&app, uri).await;
        assert_eq!(headers["x-content-type-options"], "nosniff", "{uri}");
        assert_eq!(headers["x-frame-options"], "DENY", "{uri}");
        assert_eq!(
            headers["referrer-policy"],
            "strict-origin-when-cross-origin"
        );
        assert!(headers.contains_key("content-security-policy"), "{uri}");
        assert!(!headers.contains_key("strict-transport-security"), "{uri}");
    }
    assert_eq!(fetch(&app, "/own").await.1["x-frame-options"], "SAMEORIGIN");

    let app = Headers::new().hsts(true).apply(router());
    let (_, headers, _) = fetch(&app, "/").await;
    assert_eq!(headers["strict-transport-security"], "max-age=31536000");
}
