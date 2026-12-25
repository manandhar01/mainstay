//! Keeps other sites from acting with a visitor's cookie.
//!
//! Every POST, PUT, PATCH and DELETE must say `Content-Type: application/json`. A page
//! elsewhere can't send that without asking first (a CORS preflight), which the app
//! doesn't answer. This is on top of the cookie's `SameSite`.

use axum::{
    extract::Request,
    http::{Method, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::error::Error;

/// Use with `axum::middleware::from_fn` on every route that trusts a cookie.
pub async fn json_only(req: Request, next: Next) -> Response {
    let reads = matches!(
        *req.method(),
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    );
    if !reads && !is_json(&req) {
        return Error::UnsupportedMediaType.into_response();
    }
    next.run(req).await
}

fn is_json(req: &Request) -> bool {
    req.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Method, StatusCode},
        middleware,
        routing::any,
    };
    use tower::ServiceExt;

    use super::*;

    async fn status(method: Method, content_type: Option<&str>) -> StatusCode {
        let app = Router::new()
            .route("/", any(|| async {}))
            .layer(middleware::from_fn(json_only));
        let mut req = Request::builder().method(method).uri("/");
        if let Some(t) = content_type {
            req = req.header("content-type", t);
        }
        app.oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn a_change_must_be_json() {
        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            for t in [
                None,
                Some("text/plain"),
                Some("application/x-www-form-urlencoded"),
            ] {
                assert_eq!(status(method.clone(), t).await.as_u16(), 415);
            }
            for t in ["application/json", "Application/JSON; charset=utf-8"] {
                assert_eq!(status(method.clone(), Some(t)).await.as_u16(), 200);
            }
        }
        assert_eq!(status(Method::GET, None).await.as_u16(), 200);
    }
}
