//! Whether the app can do its work, for monitoring and deploys.
//!
//! Every app has it at `GET /api/health`, without sign-in, so that monitoring and deploy scripts
//! ask each one the same way. If a web app of its own stands in front, ask through that one: then
//! 200 means that both work. The answer is open to all, so nothing else goes in, such as the
//! app's version.

use std::time::Duration;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use sqlx::PgPool;

/// A database slower than this counts as down.
const LIMIT: Duration = Duration::from_secs(2);

/// As an answer: 200, or 503 when the database is down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Health {
    /// `ok` or `down`.
    pub status: &'static str,
    pub database: bool,
}

/// Asks the database for an answer. Use it from the app's own `GET /api/health` handler.
pub async fn check(db: &PgPool) -> Health {
    let asked = sqlx::query("SELECT 1").execute(db);
    let database = matches!(tokio::time::timeout(LIMIT, asked).await, Ok(Ok(_)));
    Health {
        status: if database { "ok" } else { "down" },
        database,
    }
}

impl IntoResponse for Health {
    fn into_response(self) -> Response {
        let status = if self.database {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        (status, Json(self)).into_response()
    }
}
