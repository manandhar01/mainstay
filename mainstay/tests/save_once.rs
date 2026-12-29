//! Saves that are sent twice, through a small app with a real database.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use http_body_util::BodyExt;
use mainstay::{
    error::Error,
    save_once::{self, Answer, Earlier, Key, Once},
};
use mainstay_test::{TestDb, table};
use serde_json::{Value, json};
use sqlx::{PgPool, migrate::Migrator};
use tower::ServiceExt;

static MIGRATOR: Migrator = sqlx::migrate!("tests/tables");

const KEY: &str = "0123456789abcdef";

async fn database() -> (TestDb, PgPool) {
    let db = TestDb::new("mstonce", &MIGRATOR).await;
    let pool = db.pool();
    sqlx::raw_sql(
        "CREATE TABLE things (name TEXT UNIQUE); INSERT INTO sys_users DEFAULT VALUES; \
         INSERT INTO sys_users DEFAULT VALUES;",
    )
    .execute(&pool)
    .await
    .unwrap();
    (db, pool)
}

/// Saves a thing for the user in `x-user`. "slow" takes a while; "bad" is refused after the claim.
async fn save(
    State(db): State<PgPool>,
    headers: HeaderMap,
    key: Key,
    Json(sent): Json<Value>,
) -> Result<Response, Error> {
    let user = headers["x-user"].to_str().unwrap().parse().unwrap();
    let once = key.of(user, "thing", &sent).unwrap();
    let mut tx = db.begin().await?;
    if let Some(earlier) = once.claim(&mut tx).await? {
        let Some(answer) = earlier.answer.filter(|_| earlier.same) else {
            return Ok(StatusCode::CONFLICT.into_response());
        };
        let status = StatusCode::from_u16(answer.status).unwrap();
        return Ok((status, Json(answer.response)).into_response());
    }
    let name = sent["name"].as_str().unwrap();
    if name == "bad" {
        return Ok(StatusCode::UNPROCESSABLE_ENTITY.into_response());
    }
    sqlx::query("INSERT INTO things VALUES ($1)")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    if name == "slow" {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let answer = Answer {
        status: 201,
        response: Some(json!({ "name": name })),
    };
    once.keep(&mut tx, &answer).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(answer.response)).into_response())
}

/// Sends a thing with these keys, and gives the status and the body.
async fn send(db: &PgPool, user: i64, keys: &[&[u8]], name: &str) -> (u16, String) {
    let app = Router::new()
        .route("/things", post(save))
        .with_state(db.clone());
    let mut request = Request::post("/things")
        .header("content-type", "application/json")
        .header("x-user", user.to_string());
    for key in keys {
        request = request.header("idempotency-key", *key);
    }
    let body = Body::from(json!({ "name": name }).to_string());
    let answer = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = answer.status().as_u16();
    let body = answer.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

async fn count(db: &PgPool, table: &'static str) -> i64 {
    let sql = match table {
        "things" => "SELECT count(*) FROM things",
        _ => "SELECT count(*) FROM sys_saved_requests",
    };
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

/// As the extractor gives it.
async fn key(key: Option<&str>) -> Key {
    use axum::extract::FromRequestParts;
    let mut request = Request::get("/");
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let (mut parts, ()) = request.body(()).unwrap().into_parts();
    Key::from_request_parts(&mut parts, &()).await.ok().unwrap()
}

async fn once(user: i64, sent_with: &str, what: &str, sent: &Value) -> Once {
    key(Some(sent_with)).await.of(user, what, sent).unwrap()
}

#[tokio::test]
async fn a_key_tells_its_hash() {
    let hash = mainstay::token::hash_hex(KEY);
    assert_eq!(key(Some(KEY)).await.hash(), Some(hash));
    assert_eq!(key(None).await.hash(), None);
}

#[tokio::test]
async fn the_copy_is_the_table() {
    let (_db, pool) = database().await;
    table::assert_same(&pool, "sys_saved_requests", save_once::SQL).await;
}

#[tokio::test]
async fn sent_again_is_saved_once() {
    let (_db, pool) = database().await;
    for _ in 0..2 {
        let answer = send(&pool, 1, &[KEY.as_bytes()], "a").await;
        assert_eq!(answer, (201, r#"{"name":"a"}"#.into()));
    }
    assert_eq!(count(&pool, "things").await, 1);
}

#[tokio::test]
async fn two_at_once_are_saved_once() {
    let (_db, pool) = database().await;
    let started = Instant::now();
    let key = [KEY.as_bytes()];
    let second = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        send(&pool, 1, &key, "slow").await
    };
    let (a, b) = tokio::join!(send(&pool, 1, &key, "slow"), second);
    assert_eq!(a, (201, r#"{"name":"slow"}"#.into()));
    assert_eq!(a, b);
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(count(&pool, "things").await, 1);
}

#[tokio::test]
async fn other_content_is_told_apart() {
    let (_db, pool) = database().await;
    send(&pool, 1, &[KEY.as_bytes()], "a").await;
    let mut conn = pool.acquire().await.unwrap();
    let first = Answer {
        status: 201,
        response: Some(json!({"name": "a"})),
    };
    for (what, name, same) in [
        ("thing", "a", true),
        ("thing", "b", false),
        ("other", "a", false),
    ] {
        let once = once(1, KEY, what, &json!({ "name": name })).await;
        let earlier = Earlier {
            same,
            answer: Some(first.clone()),
        };
        assert_eq!(once.claim(&mut conn).await.unwrap(), Some(earlier));
    }
    assert_eq!(send(&pool, 1, &[KEY.as_bytes()], "b").await.0, 409);
    assert_eq!(count(&pool, "things").await, 1);
}

#[tokio::test]
async fn a_rolled_back_save_frees_the_key() {
    let (_db, pool) = database().await;
    assert_eq!(send(&pool, 1, &[KEY.as_bytes()], "bad").await.0, 422);
    assert_eq!(send(&pool, 1, &[KEY.as_bytes()], "good").await.0, 201);
}

#[tokio::test]
async fn another_user_may_use_the_same_key() {
    let (_db, pool) = database().await;
    assert_eq!(send(&pool, 1, &[KEY.as_bytes()], "a").await.0, 201);
    assert_eq!(send(&pool, 2, &[KEY.as_bytes()], "b").await.0, 201);
    assert_eq!(count(&pool, "things").await, 2);
}

#[tokio::test]
async fn without_a_key_it_saves_each_time() {
    let (_db, pool) = database().await;
    for name in ["a", "b"] {
        assert_eq!(send(&pool, 1, &[], name).await.0, 201);
    }
    assert_eq!(count(&pool, "things").await, 2);
    assert_eq!(count(&pool, "sys_saved_requests").await, 0);
}

#[tokio::test]
async fn bad_keys_are_refused() {
    let (_db, pool) = database().await;
    let longest = "x".repeat(64);
    assert_eq!(send(&pool, 1, &[longest.as_bytes()], "a").await.0, 201);
    let long = "x".repeat(65);
    let bad: [&[&[u8]]; 6] = [
        &[b""],
        &[b"marker-15-chars"],
        &[long.as_bytes()],
        &[b"marker with spaces"],
        &[b"marker-\xff-marker-marker"],
        &[KEY.as_bytes(), KEY.as_bytes()],
    ];
    for keys in bad {
        let (status, body) = send(&pool, 1, keys, "b").await;
        assert_eq!(status, 400, "{keys:?}");
        let says = "Idempotency-Key must be 16 to 64 letters, digits, - or _";
        assert!(body.contains(says), "{body}");
        assert!(!body.contains("marker") && !body.contains(KEY), "{body}");
    }
    assert_eq!(count(&pool, "things").await, 1);
}

#[tokio::test]
async fn the_table_shows_neither_key_nor_content() {
    let (_db, pool) = database().await;
    let sent = json!({"name": "marker"});
    let mut conn = pool.acquire().await.unwrap();
    for (user, key) in [(1, "aaaaaaaaaaaaaaaa"), (2, "bbbbbbbbbbbbbbbb")] {
        let once = once(user, key, "thing", &sent).await;
        assert_eq!(once.claim(&mut conn).await.unwrap(), None);
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT content_hash, r::text FROM sys_saved_requests r ORDER BY user_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_ne!(rows[0].0, rows[1].0);
    for (_, row) in rows {
        for private in ["marker", "aaaaaaaa", "bbbbbbbb"] {
            assert!(!row.contains(private), "{row}");
        }
    }
}

#[tokio::test]
async fn an_answer_that_was_not_kept() {
    let (_db, pool) = database().await;
    let mut conn = pool.acquire().await.unwrap();
    let once = once(1, KEY, "thing", &json!(1)).await;
    assert_eq!(once.claim(&mut conn).await.unwrap(), None);
    let earlier = Earlier {
        same: true,
        answer: None,
    };
    assert_eq!(once.claim(&mut conn).await.unwrap(), Some(earlier));
}

#[tokio::test]
async fn an_answer_without_a_body() {
    let (_db, pool) = database().await;
    let mut conn = pool.acquire().await.unwrap();
    let once = once(1, KEY, "thing", &json!(1)).await;
    once.claim(&mut conn).await.unwrap();
    let answer = Answer {
        status: 204,
        response: None,
    };
    once.keep(&mut conn, &answer).await.unwrap();
    let earlier = once.earlier(&mut conn).await.unwrap().unwrap();
    assert_eq!(earlier.answer, Some(answer));
}

#[tokio::test]
async fn earlier_claims_nothing() {
    let (_db, pool) = database().await;
    let mut conn = pool.acquire().await.unwrap();
    let once = once(1, KEY, "thing", &json!(1)).await;
    assert_eq!(once.earlier(&mut conn).await.unwrap(), None);
    assert_eq!(once.claim(&mut conn).await.unwrap(), None);
}

/// Or nothing would be recorded, and nobody would know.
#[tokio::test]
async fn keep_needs_a_claim() {
    let (_db, pool) = database().await;
    let mut conn = pool.acquire().await.unwrap();
    let once = once(1, KEY, "thing", &json!(1)).await;
    let answer = Answer {
        status: 201,
        response: None,
    };
    let error = once.keep(&mut conn, &answer).await.unwrap_err();
    // Not `RowNotFound`, which is a 404.
    assert!(
        matches!(error, sqlx::Error::InvalidArgument(_)),
        "{error:?}"
    );
}

/// A refused save asks after its rollback, when its own claim is gone.
#[tokio::test]
async fn earlier_after_a_rollback() {
    let (_db, pool) = database().await;
    let once = once(1, KEY, "thing", &json!(1)).await;
    let mut tx = pool.begin().await.unwrap();
    assert_eq!(once.claim(&mut tx).await.unwrap(), None);
    tx.rollback().await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(once.earlier(&mut conn).await.unwrap(), None);
}

#[tokio::test]
async fn a_deleted_user_takes_their_keys_along() {
    let (_db, pool) = database().await;
    send(&pool, 1, &[KEY.as_bytes()], "a").await;
    send(&pool, 2, &[KEY.as_bytes()], "b").await;
    sqlx::query("DELETE FROM sys_users WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(count(&pool, "sys_saved_requests").await, 1);
}

#[tokio::test]
async fn purge_spares_the_recent() {
    let (_db, pool) = database().await;
    send(&pool, 1, &[KEY.as_bytes()], "a").await;
    send(&pool, 2, &[KEY.as_bytes()], "b").await;
    let age = "UPDATE sys_saved_requests SET created_at = now() - make_interval( \
               days => CASE WHEN user_id = 1 THEN 8 ELSE 6 END)";
    sqlx::query(age).execute(&pool).await.unwrap();
    let week = Duration::from_secs(7 * 24 * 3600);
    assert_eq!(save_once::purge(&pool, week).await.unwrap(), 1);
    let left: i64 = sqlx::query_scalar("SELECT user_id FROM sys_saved_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 2);
}
