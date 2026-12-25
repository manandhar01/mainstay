//! A database per test, as an app's tests use it.

use mainstay_test::TestDb;
use sqlx::migrate::Migrator;

static MIGRATOR: Migrator = sqlx::migrate!();

async fn count(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM t")
        .fetch_one(&db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn tests_dont_see_each_others_rows() {
    let (a, b) = tokio::join!(
        TestDb::new("mstself", &MIGRATOR),
        TestDb::new("mstself", &MIGRATOR)
    );
    sqlx::query("INSERT INTO t VALUES (1)")
        .execute(&a.pool())
        .await
        .unwrap();
    assert_eq!((count(&a).await, count(&b).await), (1, 0));
}

#[tokio::test]
async fn it_is_gone_afterwards() {
    let seen_from = TestDb::new("mstself", &MIGRATOR).await;
    let db = TestDb::new("mstself", &MIGRATOR).await;
    let name: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(&db.pool())
        .await
        .unwrap();
    let exists = async || -> bool {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(&name)
            .fetch_one(&seen_from.pool())
            .await
            .unwrap()
    };
    assert!(exists().await);
    drop(db);
    assert!(!exists().await);
}

#[tokio::test]
#[should_panic(expected = "app name")]
async fn a_strange_name_is_refused() {
    TestDb::new("x\"; DROP", &MIGRATOR).await;
}
