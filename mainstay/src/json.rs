//! Reading JSON bodies. Every refusal has the usual error body and never repeats a value
//! that was sent, which serde's own messages do.

use axum::{
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, error::Category, value::RawValue};

use crate::error::{Error, FormErrors, Result};

const WRONG: &str = "has the wrong form";

/// Like `axum::Json`, with refusals as [`Error`].
#[derive(Debug, Clone, Copy, Default)]
pub struct Json<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Json<T> {
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        // The text of it, known to be JSON. As a `Value`, a small body can fill a lot of memory.
        let axum::Json(text) = axum::Json::<Box<RawValue>>::from_request(req, state)
            .await
            .map_err(refusal)?;
        let mut json = serde_json::Deserializer::from_str(text.get());
        serde_path_to_error::deserialize(&mut json)
            .map(Self)
            .map_err(|e| match e.inner().classify() {
                Category::Data => wrong_form(&e),
                // Such as a number too big for any type, which shows only once it is read.
                _ => not_json(),
            })
    }
}

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        axum::Json(self.0).into_response()
    }
}

fn refusal(e: JsonRejection) -> Error {
    match e {
        JsonRejection::MissingJsonContentType(_) => Error::UnsupportedMediaType,
        e if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            Error::PayloadTooLarge("The request is too large".into())
        }
        _ => not_json(),
    }
}

fn not_json() -> Error {
    Error::BadRequest("The request isn't valid JSON".into())
}

/// Reads JSON that is already parsed, for an app that checks it first. A wrong value is
/// a form error on its field, such as `lines[1].qty`.
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_path_to_error::deserialize(value).map_err(|e| wrong_form(&e))
}

fn wrong_form(e: &serde_path_to_error::Error<serde_json::Error>) -> Error {
    let path = match e.path().to_string() {
        path if path == "." => String::new(),
        path => path,
    };
    // serde names a missing field in its message, and the path stops at its parent.
    let text = e.inner().to_string();
    let missing = text
        .strip_prefix("missing field `")
        .and_then(|rest| rest.split('`').next());
    match missing {
        Some(field) if path.is_empty() => FormErrors::single(field, "is required"),
        Some(field) => FormErrors::single(&format!("{path}.{field}"), "is required"),
        None if path.is_empty() => FormErrors::other_only("The request has the wrong form"),
        None => FormErrors::single(&path, WRONG),
    }
}

/// [`Json`] whose value also passes its `validator` rules.
#[cfg(feature = "validate")]
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidJson<T>(pub T);

#[cfg(feature = "validate")]
impl<S: Send + Sync, T: DeserializeOwned + validator::Validate> FromRequest<S> for ValidJson<T> {
    type Rejection = Error;

    async fn from_request(req: Request, state: &S) -> Result<Self> {
        let Json(value) = Json::<T>::from_request(req, state).await?;
        value
            .validate()
            .map_err(|e| Error::Form(to_form_errors(&e)))?;
        Ok(Self(value))
    }
}

/// Broken rules as form errors, nested ones by path.
#[cfg(feature = "validate")]
pub fn to_form_errors(errors: &validator::ValidationErrors) -> FormErrors {
    let mut out = FormErrors::new();
    flatten(errors, "", &mut out);
    out
}

#[cfg(feature = "validate")]
fn flatten(errors: &validator::ValidationErrors, prefix: &str, out: &mut FormErrors) {
    use validator::ValidationErrorsKind::{Field, List, Struct};
    for (field, kind) in errors.errors() {
        let path = if prefix.is_empty() {
            field.to_string()
        } else {
            format!("{prefix}.{field}")
        };
        match kind {
            Field(broken) => {
                for rule in broken {
                    let message = match (&rule.message, rule.code.as_ref()) {
                        (Some(message), _) => message.to_string(),
                        (None, "email") => "must be a valid email address".into(),
                        (None, "length") => "has an invalid length".into(),
                        (None, "range") => "is out of range".into(),
                        (None, "required") => "is required".into(),
                        (None, code) => format!("is invalid ({code})"),
                    };
                    out.column(&path, message);
                }
            }
            Struct(inner) => flatten(inner, &path, out),
            List(items) => {
                for (index, inner) in items {
                    flatten(inner, &format!("{path}[{index}]"), out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::{Router, body::Body, extract::DefaultBodyLimit, http::StatusCode, routing::post};
    use http_body_util::BodyExt;
    use serde::Deserialize;
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    #[allow(dead_code)]
    enum Kind {
        One,
    }

    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Line {
        qty: i32,
    }

    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Form {
        age: i32,
        kind: Option<Kind>,
        #[serde(default)]
        lines: Vec<Line>,
    }

    const JSON: Option<&str> = Some("application/json");

    async fn send(content_type: Option<&str>, body: &str) -> (StatusCode, Value) {
        let app = Router::new()
            .route("/", post(|Json(f): Json<Form>| async move { Json(f.age) }))
            .layer(DefaultBodyLimit::max(200));
        let mut req = Request::post("/");
        if let Some(t) = content_type {
            req = req.header("content-type", t);
        }
        let res = app
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).expect("the answer is JSON");
        (status, body)
    }

    async fn columns(body: &str) -> Value {
        let (status, answer) = send(Some("application/json"), body).await;
        assert_eq!(status.as_u16(), 422, "{answer}");
        assert!(!answer.to_string().contains("hunter2"), "{answer}");
        answer["columns"].clone()
    }

    #[tokio::test]
    async fn a_good_body_is_read() {
        for t in ["application/json", "application/json; charset=utf-8"] {
            assert_eq!(
                send(Some(t), r#"{"age":3}"#).await,
                (StatusCode::OK, json!(3))
            );
        }
    }

    #[tokio::test]
    async fn a_wrong_value_names_its_field_only() {
        let wrong = "has the wrong form";
        assert_eq!(
            columns(r#"{"age":"hunter2"}"#).await,
            json!({"age": [wrong]})
        );
        assert_eq!(
            columns(r#"{"age":1,"lines":[{"qty":1},{"qty":"hunter2"}]}"#).await,
            json!({"lines[1].qty": [wrong]})
        );
        assert_eq!(
            columns(r#"{"age":1,"kind":"hunter2"}"#).await,
            json!({"kind": [wrong]})
        );
    }

    #[tokio::test]
    async fn a_missing_field_is_required() {
        assert_eq!(columns("{}").await, json!({"age": ["is required"]}));
        assert_eq!(
            columns(r#"{"age":1,"lines":[{}]}"#).await,
            json!({"lines[0].qty": ["is required"]})
        );
    }

    #[tokio::test]
    async fn a_wrong_whole_is_no_field() {
        let (status, body) = send(Some("application/json"), r#""hunter2""#).await;
        assert_eq!(status.as_u16(), 422);
        assert_eq!(body["columns"], json!({}));
        assert_eq!(body["others"], json!(["The request has the wrong form"]));
    }

    #[tokio::test]
    async fn refusals_have_a_code() {
        let long = format!(r#"{{"age":1,"x":"{}"}}"#, "x".repeat(300));
        let cases = [
            (Some("application/json"), r#"{"age":"#, 400, "BAD_REQUEST"),
            (Some("application/json"), "", 400, "BAD_REQUEST"),
            (None, r#"{"age":1}"#, 415, "UNSUPPORTED_MEDIA_TYPE"),
            (
                Some("text/plain"),
                r#"{"age":1}"#,
                415,
                "UNSUPPORTED_MEDIA_TYPE",
            ),
            (Some("application/json"), &long, 413, "PAYLOAD_TOO_LARGE"),
        ];
        for (content_type, body, status, code) in cases {
            let (got, answer) = send(content_type, body).await;
            assert_eq!(got.as_u16(), status, "{answer}");
            assert_eq!(answer["code"], code);
        }
    }

    /// Building the whole of it as a `Value` first would keep the last one, and could take a
    /// hundred times the body's size in memory for parts nobody reads.
    #[tokio::test]
    async fn the_body_is_read_straight_into_its_type() {
        assert_eq!(
            columns(r#"{"age":1,"age":2,"kind":"one"}"#).await,
            json!({}),
            "a repeated field is refused"
        );
        let deep = format!(r#"{{"x":{}{},"age":3}}"#, "[".repeat(90), "]".repeat(90));
        assert_eq!(send(JSON, &deep).await, (StatusCode::OK, json!(3)));
    }

    /// Whatever isn't JSON is a 400, also where it only shows once its field is read.
    #[tokio::test]
    async fn broken_json_is_no_form_error() {
        let nested = format!(r#"{{"age":1,"x":{}"#, "[".repeat(150));
        for body in [
            r#"{"age":1} hunter2"#,
            r#"{"age":"hunter2","kind":"#,
            r#"{"age":1e999}"#,
            r#"{"age":1,"kind":"\ud800"}"#,
            r#"{"age":1,"x":"\q"}"#,
            &nested,
        ] {
            let (status, answer) = send(JSON, body).await;
            assert_eq!(status.as_u16(), 400, "{body}: {answer}");
            assert_eq!(answer["message"], "The request isn't valid JSON");
        }
    }

    #[cfg(feature = "validate")]
    mod validate {
        use validator::Validate;

        use super::*;

        #[derive(Deserialize, Validate)]
        struct Line {
            #[validate(length(min = 1, message = "name is required"))]
            name: String,
        }

        #[derive(Deserialize, Validate)]
        struct Form {
            #[validate(email)]
            email: String,
            #[validate(nested)]
            lines: Vec<Line>,
        }

        async fn read(body: Value) -> Result<Form> {
            let req = Request::post("/")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            ValidJson::from_request(req, &())
                .await
                .map(|ValidJson(f)| f)
        }

        #[tokio::test]
        async fn rules_are_checked_at_any_depth() {
            let bad = json!({"email": "nope", "lines": [{"name": "ok"}, {"name": ""}]});
            let Err(Error::Form(errors)) = read(bad).await else {
                panic!("accepted");
            };
            assert_eq!(errors.columns["email"], ["must be a valid email address"]);
            assert_eq!(errors.columns["lines[1].name"], ["name is required"]);

            let good = json!({"email": "a@b.example", "lines": []});
            assert_eq!(read(good).await.unwrap().email, "a@b.example");
        }
    }
}
