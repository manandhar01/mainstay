//! One error type for handlers, and the JSON a client gets for it.

use std::{collections::BTreeMap, fmt, time::Duration};

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::{cause, limit::TooMany};

pub type Result<T> = std::result::Result<T, Error>;

/// What a handler can fail with. An app uses it as its own:
/// `pub use mainstay::error::{Error as AppError, Result as AppResult};`
///
/// Printing one is safe for a log as far as [`cause`] goes: a database or internal error prints
/// no value, also with `{:?}`. The other texts are the app's own, written for the client.
#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("form submission failed")]
    Form(FormErrors),
    #[error("{0}")]
    BadRequest(String),
    #[error("unauthorized")]
    Unauthorized,
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    PayloadTooLarge(String),
    #[error("unsupported media type")]
    UnsupportedMediaType,
    #[error("{message}")]
    TooManyRequests {
        message: String,
        /// Sent as `Retry-After`.
        retry_after: Option<Duration>,
    },
    /// An app's own code; see [`Error::custom`].
    #[error("{message}")]
    Custom {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
    /// Logged with [`cause::of_database`], never shown. A row that isn't there is a 404, and a
    /// database that can't be reached a 503 with the code `DATABASE_UNAVAILABLE`; see
    /// [`cause::database_unreachable`] for what counts. Any other is a 500.
    ///
    /// **That 503 doesn't prove that nothing was saved.** The connection can be lost after
    /// Postgres has saved a change and before it says so. An app that recognises a save sent
    /// again must go on doing so after a 503, and not take it for "not saved".
    #[cfg(feature = "db")]
    #[error("{}", cause::of_database(.0))]
    Database(#[from] sqlx::Error),
    /// Logged with [`cause::of`], never shown. A 500, or the same 503 as
    /// [`Error::Database`] if a database that can't be reached is behind it.
    #[error("{}", cause::of(.0))]
    Internal(#[from] anyhow::Error),
}

/// As derived, but for the two whose own `Debug` can hold a value.
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, text): (_, &dyn fmt::Debug) = match self {
            Self::Unauthorized => return f.write_str("Unauthorized"),
            Self::UnsupportedMediaType => return f.write_str("UnsupportedMediaType"),
            Self::TooManyRequests {
                message,
                retry_after,
            } => {
                return f
                    .debug_struct("TooManyRequests")
                    .field("message", message)
                    .field("retry_after", retry_after)
                    .finish();
            }
            Self::Custom {
                status,
                code,
                message,
            } => {
                return f
                    .debug_struct("Custom")
                    .field("status", status)
                    .field("code", code)
                    .field("message", message)
                    .finish();
            }
            Self::Form(errors) => ("Form", errors),
            Self::BadRequest(m) => ("BadRequest", m),
            Self::Forbidden(m) => ("Forbidden", m),
            Self::NotFound(m) => ("NotFound", m),
            Self::Conflict(m) => ("Conflict", m),
            Self::PayloadTooLarge(m) => ("PayloadTooLarge", m),
            #[cfg(feature = "db")]
            Self::Database(e) => ("Database", &cause::of_database(e)),
            Self::Internal(e) => ("Internal", &cause::of(e)),
        };
        f.debug_tuple(name).field(text).finish()
    }
}

impl Error {
    /// An error with an app's own `code`, for a client that must tell it apart.
    pub fn custom(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self::Custom {
            status,
            code,
            message: message.into(),
        }
    }
}

impl From<crate::config::ConfigError> for Error {
    fn from(e: crate::config::ConfigError) -> Self {
        Self::Internal(e.into())
    }
}

impl From<TooMany> for Error {
    fn from(e: TooMany) -> Self {
        let minutes = e.retry_after.as_secs().div_ceil(60).max(1);
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        Self::TooManyRequests {
            message: format!("Too many attempts. Try again in {minutes} {unit}."),
            retry_after: Some(e.retry_after),
        }
    }
}

#[cfg(feature = "password")]
impl From<crate::password::PasswordError> for Error {
    fn from(e: crate::password::PasswordError) -> Self {
        Self::Internal(e.into())
    }
}

/// What is wrong with a form: per field, and as a whole.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct FormErrors {
    pub columns: BTreeMap<String, Vec<String>>,
    pub others: Vec<String>,
}

impl FormErrors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn column(&mut self, column: &str, message: impl Into<String>) -> &mut Self {
        self.columns
            .entry(column.to_string())
            .or_default()
            .push(message.into());
        self
    }

    pub fn other(&mut self, message: impl Into<String>) -> &mut Self {
        self.others.push(message.into());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty() && self.others.is_empty()
    }

    pub fn into_result(self) -> Result<()> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(Error::Form(self))
        }
    }

    /// An error about one field.
    pub fn single(column: &str, message: impl Into<String>) -> Error {
        let mut errors = Self::new();
        errors.column(column, message);
        Error::Form(errors)
    }

    /// An error about the whole request, not one field.
    pub fn other_only(message: impl Into<String>) -> Error {
        let mut errors = Self::new();
        errors.other(message);
        Error::Form(errors)
    }
}

/// The body of every error answer.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ErrorBody {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub others: Option<Vec<String>>,
}

/// The usual body for an address that isn't there: `router.fallback(error::no_such_address)`.
/// An app that serves a web app puts it on the router of its API, and the web app on the outer.
pub async fn no_such_address() -> Error {
    Error::NotFound("Not found".into())
}

/// The usual body for a method an address doesn't have, a 405. axum adds which it has, as
/// `Allow`: `router.method_not_allowed_fallback(error::wrong_method)`.
///
/// Call that after the last route, nested ones included: it only changes those already there.
pub async fn wrong_method() -> Error {
    let status = StatusCode::METHOD_NOT_ALLOWED;
    Error::custom(status, "METHOD_NOT_ALLOWED", "Method not allowed")
}

fn answer(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    let body = ErrorBody {
        code,
        message: message.into(),
        columns: None,
        others: None,
    };
    (status, Json(body)).into_response()
}

/// For an error that isn't the client's: logs why, and says only which sort it is.
fn failed(error: &(dyn std::error::Error + 'static), why: String, what: &str) -> Response {
    #[cfg(feature = "db")]
    if cause::database_unreachable(error) {
        tracing::error!(error = %why, "the database can't be reached");
        return answer(
            StatusCode::SERVICE_UNAVAILABLE,
            "DATABASE_UNAVAILABLE",
            "The database can't be reached. Try again shortly.",
        );
    }
    #[cfg(not(feature = "db"))]
    let _ = error;
    tracing::error!(error = %why, "{what}");
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        "INTERNAL_ERROR",
        "Internal server error",
    )
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Error::Form(errors) => {
                let body = ErrorBody {
                    code: "FORM_ERROR",
                    message: "Form submission failed".into(),
                    columns: Some(errors.columns),
                    others: Some(errors.others),
                };
                (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
            }
            Error::BadRequest(m) => answer(StatusCode::BAD_REQUEST, "BAD_REQUEST", m),
            Error::Unauthorized => answer(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", "Unauthorized"),
            Error::Forbidden(m) => answer(StatusCode::FORBIDDEN, "FORBIDDEN", m),
            Error::NotFound(m) => answer(StatusCode::NOT_FOUND, "NOT_FOUND", m),
            Error::Conflict(m) => answer(StatusCode::CONFLICT, "CONFLICT", m),
            Error::PayloadTooLarge(m) => {
                answer(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE", m)
            }
            Error::UnsupportedMediaType => answer(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "UNSUPPORTED_MEDIA_TYPE",
                "Send the request with Content-Type: application/json",
            ),
            Error::TooManyRequests {
                message,
                retry_after,
            } => {
                let mut res = answer(StatusCode::TOO_MANY_REQUESTS, "TOO_MANY_REQUESTS", message);
                if let Some(wait) = retry_after {
                    // Rounded up: a client that comes back early is refused again.
                    let seconds = wait.as_millis().div_ceil(1000).max(1) as u64;
                    res.headers_mut()
                        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
                }
                res
            }
            Error::Custom {
                status,
                code,
                message,
            } => answer(status, code, message),
            #[cfg(feature = "db")]
            Error::Database(sqlx::Error::RowNotFound) => {
                answer(StatusCode::NOT_FOUND, "NOT_FOUND", "Record not found")
            }
            #[cfg(feature = "db")]
            Error::Database(e) => failed(&e, cause::of_database(&e), "database error"),
            Error::Internal(e) => failed(e.as_ref(), cause::of(&e), "internal error"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http_body_util::BodyExt;
    use serde_json::{Value, json};

    use super::*;

    async fn answer(error: Error) -> (StatusCode, axum::http::HeaderMap, Value) {
        let res = error.into_response();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn every_variant() {
        let m = || "Text".to_string();
        let cases = [
            (
                FormErrors::other_only("x"),
                422,
                "FORM_ERROR",
                "Form submission failed",
            ),
            (Error::BadRequest(m()), 400, "BAD_REQUEST", "Text"),
            (Error::Unauthorized, 401, "UNAUTHORIZED", "Unauthorized"),
            (Error::Forbidden(m()), 403, "FORBIDDEN", "Text"),
            (Error::NotFound(m()), 404, "NOT_FOUND", "Text"),
            (Error::Conflict(m()), 409, "CONFLICT", "Text"),
            (
                Error::PayloadTooLarge(m()),
                413,
                "PAYLOAD_TOO_LARGE",
                "Text",
            ),
            (
                Error::UnsupportedMediaType,
                415,
                "UNSUPPORTED_MEDIA_TYPE",
                "Send the request with Content-Type: application/json",
            ),
            (
                Error::TooManyRequests {
                    message: m(),
                    retry_after: None,
                },
                429,
                "TOO_MANY_REQUESTS",
                "Text",
            ),
            (
                Error::custom(StatusCode::FORBIDDEN, "ENV_LOCKED", "Unlock first"),
                403,
                "ENV_LOCKED",
                "Unlock first",
            ),
        ];
        for (error, status, code, message) in cases {
            let (got, headers, body) = answer(error).await;
            assert_eq!(got.as_u16(), status, "{code}");
            assert_eq!(body["code"], code);
            assert_eq!(body["message"], message);
            assert_eq!(body.get("columns").is_some(), code == "FORM_ERROR");
            assert_eq!(body.get("others").is_some(), code == "FORM_ERROR");
            let fields = body.as_object().unwrap().len();
            assert_eq!(fields, if code == "FORM_ERROR" { 4 } else { 2 }, "{body}");
            assert!(!headers.contains_key("retry-after"));
        }
    }

    #[tokio::test]
    async fn form_body() {
        let (_, _, body) = answer(FormErrors::single("email", "is required")).await;
        assert_eq!(
            body,
            json!({
                "code": "FORM_ERROR",
                "message": "Form submission failed",
                "columns": {"email": ["is required"]},
                "others": [],
            })
        );
    }

    #[test]
    fn debug_is_as_derived() {
        for (error, text) in [
            (Error::Unauthorized, "Unauthorized"),
            (Error::NotFound("Text".into()), r#"NotFound("Text")"#),
            (
                FormErrors::other_only("x"),
                r#"Form(FormErrors { columns: {}, others: ["x"] })"#,
            ),
            (
                Error::custom(StatusCode::FORBIDDEN, "LOCKED", "Text"),
                r#"Custom { status: 403, code: "LOCKED", message: "Text" }"#,
            ),
            (
                Error::TooManyRequests {
                    message: "Text".into(),
                    retry_after: None,
                },
                r#"TooManyRequests { message: "Text", retry_after: None }"#,
            ),
        ] {
            assert_eq!(format!("{error:?}"), text);
        }
    }

    #[test]
    fn no_form_errors_is_ok() {
        assert!(FormErrors::new().into_result().is_ok());
        let mut errors = FormErrors::new();
        errors.column("a", "x").other("y");
        assert!(matches!(errors.into_result(), Err(Error::Form(_))));
    }

    #[tokio::test]
    async fn too_many_says_when() {
        let wait = |ms| {
            Error::from(TooMany {
                retry_after: Duration::from_millis(ms),
            })
        };
        let (status, headers, body) = answer(wait(90_000)).await;
        assert_eq!(status.as_u16(), 429);
        assert_eq!(headers["retry-after"], "90");
        assert_eq!(
            body["message"],
            "Too many attempts. Try again in 2 minutes."
        );
        let (_, headers, body) = answer(wait(200)).await;
        assert_eq!(headers["retry-after"], "1");
        assert_eq!(body["message"], "Too many attempts. Try again in 1 minute.");
    }

    /// What `f` logs, as text.
    fn logged(f: impl FnOnce()) -> String {
        use std::sync::{Arc, Mutex, Once};
        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // For the threads of the other tests: if one of them logs a line first and nobody
        // listens there, `tracing` can leave that line out here too.
        static ELSEWHERE: Once = Once::new();
        ELSEWHERE.call_once(|| {
            let nowhere = tracing_subscriber::fmt().with_writer(std::io::sink);
            tracing::subscriber::set_global_default(nowhere.finish()).unwrap();
        });
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = buffer.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn internal_hides_its_text() {
        let error = anyhow::anyhow!("inner").context("outer");
        let (status, _, body) = answer(error.into()).await;
        assert_eq!(status.as_u16(), 500);
        assert_eq!(
            body,
            json!({"code": "INTERNAL_ERROR", "message": "Internal server error"})
        );
        let log = logged(|| {
            let error = anyhow::anyhow!("inner").context("outer");
            drop(Error::from(error).into_response());
        });
        assert!(log.contains("ERROR") && log.contains("internal error") && log.contains("outer"));
        assert_eq!(log.lines().count(), 1, "{log}");
    }

    #[cfg(feature = "db")]
    #[tokio::test]
    async fn db_errors_log_one_line() {
        let (status, _, body) = answer(sqlx::Error::RowNotFound.into()).await;
        assert_eq!(status.as_u16(), 404);
        assert_eq!(body["message"], "Record not found");

        let log = logged(|| {
            let res = Error::from(sqlx::Error::Protocol("Text".into())).into_response();
            assert_eq!(res.status().as_u16(), 500);
        });
        assert!(
            log.contains("ERROR") && log.contains("database error"),
            "{log}"
        );
        assert!(log.contains("database error: protocol"), "{log}");
        assert!(!log.contains("Text"), "{log}");
    }

    #[cfg(feature = "password")]
    #[tokio::test]
    async fn password_failure_is_internal() {
        let (status, _, _) = answer(crate::password::PasswordError::Failed.into()).await;
        assert_eq!(status.as_u16(), 500);
    }

    #[tokio::test]
    async fn a_setting_error_is_internal() {
        let e = crate::config::ConfigError::Missing("PORT".into());
        let (status, _, body) = answer(e.into()).await;
        assert_eq!(status.as_u16(), 500);
        assert!(!body.to_string().contains("PORT"));
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn schema_names_are_the_apps_own() {
        use utoipa::ToSchema;
        assert_eq!(ErrorBody::name(), "ErrorBody");
        assert_eq!(FormErrors::name(), "FormErrors");
    }
}
