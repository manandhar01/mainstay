//! Requests straight to a router, without a network.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, HeaderName, Method, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

/// Sends requests to an app's router.
#[derive(Clone)]
pub struct Client {
    router: Router,
}

#[derive(Debug)]
pub struct Res {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// `Null` if the answer isn't JSON.
    pub body: Value,
}

impl Client {
    pub fn new(router: Router) -> Self {
        Self { router }
    }

    pub async fn send(&self, req: Request<Body>) -> Res {
        let res = match self.router.clone().oneshot(req).await {
            Ok(res) => res,
            Err(never) => match never {},
        };
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res
            .into_body()
            .collect()
            .await
            .expect("read the answer")
            .to_bytes();
        Res {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    /// A request that says it is JSON, with or without a body.
    pub async fn json(
        &self,
        method: Method,
        uri: &str,
        body: Option<Value>,
        headers: &[(HeaderName, &str)],
    ) -> Res {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            req = req.header(name, *value);
        }
        let body = body.map_or(Body::empty(), |b| Body::from(b.to_string()));
        self.send(req.body(body).expect("a valid request")).await
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        Json,
        http::{StatusCode, header},
        routing::{get, post},
    };
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn sends_and_reads_json() {
        let echo = |headers: HeaderMap, Json(body): Json<Value>| async move {
            let cookie = headers[header::COOKIE].to_str().unwrap().to_string();
            (
                StatusCode::CREATED,
                Json(json!({"body": body, "cookie": cookie})),
            )
        };
        let client = Client::new(
            Router::new()
                .route("/", post(echo))
                .route("/text", get(|| async { "plain" })),
        );
        let res = client
            .json(
                Method::POST,
                "/",
                Some(json!({"a": 1})),
                &[(header::COOKIE, "s=1")],
            )
            .await;
        assert_eq!(res.status, StatusCode::CREATED);
        assert_eq!(res.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(res.body, json!({"body": {"a": 1}, "cookie": "s=1"}));

        let res = client.json(Method::GET, "/text", None, &[]).await;
        assert_eq!((res.status, res.body), (StatusCode::OK, Value::Null));
    }
}
