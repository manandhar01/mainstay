//! What a real Postgres says when something fails, and what is answered and logged of it.
//! The person is made up.

mod support;

use std::time::Duration;

use anyhow::Context;
use axum::{
    Router,
    http::{Method, StatusCode, header},
    routing::{get, post},
};
use mainstay::{
    cause::{self, Safe},
    error::{self, Error},
    workers::Workers,
};
use mainstay_test::{Client, Res, TestDb};
use serde_json::{Value, json};
use sqlx::{
    AssertSqlSafe, Connection, Executor, PgConnection, PgPool,
    migrate::{MigrateError, Migrator},
    postgres::{PgConnectOptions, PgPoolOptions},
};
use support::Log;

static MIGRATOR: Migrator = sqlx::migrate!("../mainstay-test/migrations");

const VALUE: &str = "Zebra 9800004417";

async fn database() -> TestDb {
    TestDb::new("mstcause", &MIGRATOR).await
}

/// A failed query whose own text quotes the value.
async fn quoting(db: &PgPool) -> sqlx::Error {
    let asked = sqlx::query("SELECT $1::text::int").bind(VALUE);
    let error = asked.execute(db).await.unwrap_err();
    assert!(error.to_string().contains(VALUE), "{error}");
    error
}

async fn fails(db: &PgPool, sql: &str) -> sqlx::Error {
    db.execute(AssertSqlSafe(sql.to_string()))
        .await
        .map(|_| ())
        .expect_err(sql)
}

/// The answer to a request whose handler fails with this.
async fn answer(error: Error) -> Res {
    let error = std::sync::Mutex::new(Some(error));
    let error = std::sync::Arc::new(error);
    let handler = get(move || async move { Err::<(), _>(error.lock().unwrap().take().unwrap()) });
    let client = Client::new(Router::new().route("/", handler));
    client.json(Method::GET, "/", None, &[]).await
}

fn no_value(text: &str) {
    for part in ["Zebra", "zebra", "98000"] {
        assert!(!text.contains(part), "{part} is in: {text}");
    }
}

fn internal() -> Value {
    json!({"code": "INTERNAL_ERROR", "message": "Internal server error"})
}

fn unavailable() -> Value {
    json!({
        "code": "DATABASE_UNAVAILABLE",
        "message": "The database can't be reached. Try again shortly.",
    })
}

/// An app's own error that stands for sqlx's.
#[derive(Debug, thiserror::Error)]
enum Wrapped {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[tokio::test]
async fn a_failed_query_shows_its_value_nowhere() {
    let db = database().await;
    let db = db.pool();
    let deep = anyhow::Error::from(quoting(&db).await)
        .context("reading a line")
        .context("saving a bill");
    let inside = anyhow::Error::from(Error::from(quoting(&db).await)).context("saving a bill");
    let wrapped = anyhow::Error::from(Wrapped::from(quoting(&db).await)).context("saving a bill");
    for (error, says) in [
        (Error::from(quoting(&db).await), "database error code=22P02"),
        (deep.into(), "saving a bill: database error code=22P02"),
        (inside.into(), "saving a bill: database error code=22P02"),
        (wrapped.into(), "saving a bill: database error code=22P02"),
    ] {
        no_value(&format!("{error} {error:?}"));
        let (log, _guard) = Log::start();
        let res = answer(error).await;
        assert_eq!(res.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(res.body, internal());
        let lines = log.lines("ERROR");
        assert_eq!(lines.len(), 1, "{}", log.text());
        assert!(lines[0].contains(says), "{}", lines[0]);
        no_value(&log.text());
    }
}

#[tokio::test]
async fn a_failed_worker_logs_no_value() {
    let db = database().await;
    let pool = db.pool();
    let (log, _guard) = Log::start();
    let mut workers = Workers::new();
    workers.every("tidy", Duration::from_secs(60), move || {
        let pool = pool.clone();
        async move { Err(quoting(&pool).await).context("tidying up") }
    });
    for _ in 0..100 {
        if !log.lines("ERROR").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    workers.stop(Duration::from_secs(1)).await;
    let line = &log.lines("ERROR")[0];
    assert!(line.contains("worker tidy failed"), "{line}");
    assert!(
        line.contains("tidying up: database error code=22P02"),
        "{line}"
    );
    no_value(&log.text());
}

#[tokio::test]
async fn a_broken_rule_is_told_by_its_names() {
    let db = database().await;
    let db = db.pool();
    db.execute(
        "CREATE TABLE people (name text NOT NULL, phone text CONSTRAINT people_phone_uq UNIQUE);
         INSERT INTO people VALUES ('x', 'Zebra 9800004417')",
    )
    .await
    .unwrap();
    for (sql, says) in [
        (
            "INSERT INTO people VALUES ('y', 'Zebra 9800004417')",
            "database error code=23505 table=people constraint=people_phone_uq",
        ),
        (
            "INSERT INTO people VALUES (NULL, 'Zebra')",
            "database error code=23502 table=people column=name",
        ),
        ("SELECT 'Zebra'::date", "database error code=22007"),
        ("SELECT 'Zebra' FRM x", "database error code=42601"),
    ] {
        assert_eq!(cause::of_database(&fails(&db, sql).await), says, "{sql}");
    }
}

#[tokio::test]
async fn a_name_missing_from_the_apps_sql_is_logged() {
    let db = database().await;
    let db = db.pool();
    for (sql, says) in [
        ("SELECT nope FROM t", "code=42703 column=nope"),
        ("SELECT t.nope FROM t", "code=42703 column=t.nope"),
        (
            "INSERT INTO t (nope) VALUES (1)",
            "code=42703 column=nope table=t",
        ),
        ("UPDATE t SET nope = 1", "code=42703 column=nope table=t"),
        ("SELECT * FROM missing", "code=42P01 table=missing"),
        (
            "SELECT * FROM public.missing",
            "code=42P01 table=public.missing",
        ),
        ("INSERT INTO missing VALUES (1)", "code=42P01 table=missing"),
        ("SELECT x.id FROM t", "code=42P01 table=x"),
        ("SELECT t.id FROM t AS other", "code=42P01 table=t"),
    ] {
        let logged = cause::of_database(&fails(&db, sql).await);
        assert_eq!(logged, format!("database error {says}"), "{sql}");
    }
}

/// The same two codes, where the name is a value or can be one.
#[tokio::test]
async fn a_name_that_came_as_a_value_is_not_logged() {
    let db = database().await;
    let db = db.pool();
    for (sql, value, code) in [
        ("SELECT $1::regclass", "zebra", "42P01"),
        ("SELECT nextval($1::text)", "zebra", "42P01"),
        (
            "SELECT has_column_privilege('t', $1, 'SELECT')",
            "zebra",
            "42703",
        ),
        (
            "SELECT query_to_xml($1, true, true, '')",
            "SELECT zebra",
            "42703",
        ),
        (
            "SELECT query_to_xml($1, true, true, '')",
            "SELECT 1 FROM zebra",
            "42P01",
        ),
    ] {
        let asked = sqlx::query(sql).bind(value).execute(&db).await;
        let error = asked.map(|_| ()).expect_err(sql);
        assert!(error.to_string().contains("zebra"), "{error}");
        let logged = cause::of_database(&error);
        assert_eq!(logged, format!("database error code={code}"), "{sql}");
    }
    for (sql, code) in [
        ("SELECT 'zebra'::regclass", "42P01"),
        ("SELECT * FROM \"Zebra 9800004417\"", "42P01"),
        ("SELECT \"9800004417\" FROM t", "42703"),
        ("DO $$ BEGIN EXECUTE 'SELECT ' || 'zebra'; END $$", "42703"),
        (
            "DO $$ BEGIN RAISE 'relation \"zebra\" does not exist' USING ERRCODE = '42P01'; END $$",
            "42P01",
        ),
        (
            "DO $$ BEGIN RAISE 'column \"zebra\" does not exist' USING ERRCODE = '42703'; END $$",
            "42703",
        ),
    ] {
        let logged = cause::of_database(&fails(&db, sql).await);
        assert_eq!(logged, format!("database error code={code}"), "{sql}");
    }
}

#[test]
fn a_text_marked_safe_is_logged() {
    let safe = || Safe(format!("prices for {}", "ACME"));
    let unknown = || anyhow::anyhow!("no {VALUE}");
    let left_out = "(text left out: it could hold a value)";
    for (error, says) in [
        (safe().into(), "prices for ACME".to_string()),
        (anyhow::anyhow!(safe()), "prices for ACME".into()),
        (
            anyhow::Error::from(safe()).context("reading prices"),
            "reading prices: prices for ACME".into(),
        ),
        (
            unknown().context(safe()),
            format!("prices for ACME: {left_out}"),
        ),
        (
            unknown().context("reading prices").context(safe()),
            format!("prices for ACME: reading prices: {left_out}"),
        ),
        (
            unknown().context(safe()).context("reading prices"),
            format!("reading prices: prices for ACME: {left_out}"),
        ),
        (
            anyhow::Error::from(sqlx::Error::Protocol(VALUE.into())).context(safe()),
            "prices for ACME: database error: protocol".into(),
        ),
        // Not marked, so left out, whatever is around it.
        (unknown(), left_out.into()),
        (
            anyhow::anyhow!("plain").context(format!("for {VALUE}")),
            format!("plain: {left_out}"),
        ),
        (
            anyhow::Error::from(sqlx::Error::PoolTimedOut).context(format!("for {VALUE}")),
            "database error: pool timed out".into(),
        ),
        (
            anyhow::Error::from(safe()).context(format!("for {VALUE}")),
            "prices for ACME".into(),
        ),
    ] {
        assert_eq!(cause::of(&error), says);
    }
}

#[tokio::test]
async fn a_failed_migration_is_told_by_its_number() {
    let db = database().await;
    let db = db.pool();
    let newer = "INSERT INTO _sqlx_migrations \
                 (version, description, success, checksum, execution_time) \
                 VALUES (42, 'Zebra', true, '', 0)";
    db.execute(newer).await.unwrap();
    let error = MIGRATOR.run(&db).await.unwrap_err();
    assert_eq!(
        cause::of(&anyhow::Error::from(error).context("migrating")),
        "migrating: migration 42 was previously applied but is missing in the resolved migrations"
    );

    let failed = MigrateError::ExecuteMigration(quoting(&db).await, 7);
    assert_eq!(
        cause::of(&failed.into()),
        "migration 7 failed: database error code=22P02"
    );
    let around = MigrateError::Execute(quoting(&db).await);
    assert_eq!(cause::of(&around.into()), "database error code=22P02");
    // Not only numbers.
    no_value(&cause::of(
        &MigrateError::CreateSchemasNotSupported(VALUE.into()).into(),
    ));
    no_value(&cause::of(&MigrateError::Source(VALUE.into()).into()));
}

#[test]
fn other_errors_are_told_by_their_kind() {
    let text = |error: anyhow::Error| cause::of(&error);
    let file = std::io::Error::other(VALUE);
    assert_eq!(text(file.into()), "I/O error: other error");
    let file = std::fs::read("/no/such/zebra").unwrap_err();
    assert!(text(file.into()).starts_with("I/O error: No such file"));
    let json = serde_json::from_str::<u8>("\"Zebra\"").unwrap_err();
    assert!(json.to_string().contains("Zebra"));
    assert_eq!(
        text(json.into()),
        "JSON error: wrong form at line 1 column 7"
    );
    let setting = mainstay::config::ConfigError::Missing("PORT".into());
    assert_eq!(text(setting.into()), "PORT is required");
    // Written for the client, who may have sent the value.
    no_value(&text(Error::NotFound(VALUE.into()).into()));
    for error in [
        sqlx::Error::Decode(VALUE.into()),
        sqlx::Error::ColumnNotFound(VALUE.into()),
        sqlx::Error::Configuration(VALUE.into()),
        sqlx::Error::Io(std::io::Error::other(VALUE)),
    ] {
        let logged = cause::of_database(&error);
        assert!(logged.starts_with("database error: "), "{logged}");
        no_value(&logged);
    }
}

/// 503, and one line in the log that says why.
async fn is_unavailable(error: Error, why: &str) {
    let (log, _guard) = Log::start();
    let res = answer(error).await;
    assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE, "{why}");
    assert_eq!(res.body, unavailable());
    let lines = log.lines("ERROR");
    assert_eq!(lines.len(), 1, "{}", log.text());
    assert!(
        lines[0].contains("the database can't be reached"),
        "{lines:?}"
    );
    assert!(lines[0].contains(why), "{why}: {lines:?}");
}

#[tokio::test]
async fn a_database_that_is_not_there() {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let nowhere = PgConnectOptions::new().host("127.0.0.1").port(port);
    let direct = PgConnection::connect_with(&nowhere).await.unwrap_err();
    is_unavailable(direct.into(), "onnection refused").await;

    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(300))
        .connect_lazy_with(nowhere);
    let ask = async || pool.execute("SELECT 1").await.map(|_| ());
    is_unavailable(ask().await.unwrap_err().into(), "pool timed out").await;
    let inside = ask().await.context("saving a bill").unwrap_err();
    is_unavailable(
        inside.into(),
        "saving a bill: database error: pool timed out",
    )
    .await;
    let deeper = anyhow::Error::from(Error::from(ask().await.unwrap_err())).context("outer");
    is_unavailable(deeper.into(), "outer: database error: pool timed out").await;

    pool.close().await;
    is_unavailable(ask().await.unwrap_err().into(), "pool closed").await;
}

/// Such as a typing mistake in the settings. The name itself stays out of the log.
#[tokio::test]
async fn a_database_whose_host_is_unknown() {
    let host = "zebra.invalid";
    let ask = async || {
        let nowhere = PgConnectOptions::new().host(host);
        PgConnection::connect_with(&nowhere).await.unwrap_err()
    };
    let says = "the host's name can't be looked up";
    let direct = cause::of_database(&ask().await);
    assert_eq!(direct, format!("database error: {says}"));
    is_unavailable(ask().await.into(), says).await;

    let found = tokio::net::lookup_host((host, 80)).await.map(|_| ());
    let other = anyhow::Error::from(found.unwrap_err()).context("asking for the rates");
    let logged = cause::of(&other);
    assert_eq!(logged, format!("asking for the rates: I/O error: {says}"));
}

#[tokio::test]
async fn a_database_that_goes_away_while_in_use() {
    let db = database().await;
    let db = db.pool();
    let end = async |pid: i32| {
        let end = sqlx::query("SELECT pg_terminate_backend($1)").bind(pid);
        end.execute(&db).await.unwrap();
    };
    let own_pid = "SELECT pg_backend_pid()";

    let mut busy = db.acquire().await.unwrap();
    let pid: i32 = sqlx::query_scalar(own_pid)
        .fetch_one(&mut *busy)
        .await
        .unwrap();
    let (asked, ()) = tokio::join!(busy.execute("SELECT pg_sleep(20)"), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        end(pid).await;
    });
    is_unavailable(asked.map(|_| ()).unwrap_err().into(), "code=57P01").await;
    let again = busy.execute("SELECT 1").await.map(|_| ()).unwrap_err();
    is_unavailable(again.into(), "connection lost").await;
    drop(busy);

    let mut tx = db.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(own_pid)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    end(pid).await;
    let commit = tx.commit().await.unwrap_err();
    is_unavailable(commit.into(), "database error").await;
}

#[tokio::test]
async fn a_full_pool() {
    let db = database().await;
    let options = (*db.pool().connect_options()).clone();
    let small = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy_with(options);
    let held = small.acquire().await.unwrap();
    let error = small.acquire().await.map(|_| ()).unwrap_err();
    is_unavailable(error.into(), "pool timed out").await;
    drop(held);
}

/// By code: starting, stopping, crashed, too many connections, lost. Nothing else.
#[tokio::test]
async fn which_codes_mean_unreachable() {
    let db = database().await;
    let db = db.pool();
    for (code, unreachable) in [
        ("57P01", true),
        ("57P02", true),
        ("57P03", true),
        ("53300", true),
        ("08006", true),
        ("57014", false),
        ("28P01", false),
        ("3D000", false),
        ("40P01", false),
        ("42P01", false),
        ("XX000", false),
    ] {
        let sql = format!("DO $$ BEGIN RAISE 'x' USING ERRCODE = '{code}'; END $$");
        let error = fails(&db, &sql).await;
        assert_eq!(cause::database_unreachable(&error), unreachable, "{code}");
    }
    assert!(!cause::database_unreachable(&sqlx::Error::RowNotFound));
    let file = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
    assert!(
        !cause::database_unreachable(file.as_ref()),
        "not the database's"
    );
}

#[tokio::test]
async fn an_unknown_address_and_a_wrong_method() {
    let nested = Router::new().route("/deep", post(async || ()));
    let app = Router::new()
        .route("/", get(async || ()).post(async || ()))
        .nest("/api", nested)
        .fallback(error::no_such_address)
        .method_not_allowed_fallback(error::wrong_method);
    let client = Client::new(app);

    let res = client.json(Method::GET, "/zebra?a=zebra", None, &[]).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(
        res.body,
        json!({"code": "NOT_FOUND", "message": "Not found"})
    );
    assert!(!res.headers.contains_key(header::ALLOW));

    for (uri, allow) in [("/", "GET,HEAD,POST"), ("/api/deep", "POST")] {
        let res = client.json(Method::DELETE, uri, None, &[]).await;
        assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(
            res.body,
            json!({"code": "METHOD_NOT_ALLOWED", "message": "Method not allowed"})
        );
        assert_eq!(res.headers[header::ALLOW], allow);
    }
}
