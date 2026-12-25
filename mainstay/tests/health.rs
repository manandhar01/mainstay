//! Health with the database up, down and silent.

use std::time::{Duration, Instant};

use axum::{
    Router,
    http::{Method, StatusCode},
    routing::get,
};
use mainstay::health;
use mainstay_test::{Client, Res, TestDb};
use serde_json::json;
use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};

static MIGRATOR: Migrator = sqlx::migrate!("../mainstay-test/migrations");

async fn ask(db: PgPool) -> Res {
    let app = Router::new().route(
        "/health",
        get(move || async move { health::check(&db).await }),
    );
    Client::new(app)
        .json(Method::GET, "/health", None, &[])
        .await
}

#[tokio::test]
async fn ok_with_a_database() {
    let db = TestDb::new("msthealth", &MIGRATOR).await;
    let res = ask(db.pool()).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.body, json!({"status": "ok", "database": true}));
}

#[tokio::test]
async fn down_without_one_and_soon() {
    // One address refuses connections; the other takes them and never answers.
    let refuses = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let refused = refuses.local_addr().unwrap();
    drop(refuses);
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    for addr in [refused, silent.local_addr().unwrap()] {
        let url = format!("postgres://x@{addr}/x");
        let started = Instant::now();
        let res = ask(PgPoolOptions::new().connect_lazy(&url).unwrap()).await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(res.body, json!({"status": "down", "database": false}));
    }
}
