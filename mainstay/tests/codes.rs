//! One-time codes, with a real database.

use std::time::Duration;

use mainstay::codes::{self, Checked, For, NotMade};
use mainstay_test::{TestDb, table};
use sqlx::{PgPool, migrate::Migrator};
use tokio::task::JoinSet;

static MIGRATOR: Migrator = sqlx::migrate!("tests/tables");

const RAM: For = For {
    user_id: Some(1),
    email: "ram@example.com",
    purpose: "reset",
};

/// With the users 1 and 2.
async fn database() -> (TestDb, PgPool) {
    let db = TestDb::new("mstcodes", &MIGRATOR).await;
    let pool = db.pool();
    run(
        &pool,
        "INSERT INTO sys_users DEFAULT VALUES; INSERT INTO sys_users DEFAULT VALUES;",
    )
    .await;
    (db, pool)
}

async fn run(db: &PgPool, sql: &'static str) {
    sqlx::raw_sql(sql).execute(db).await.unwrap();
}

async fn make(db: &PgPool, whose: &For<'_>) -> Result<String, NotMade> {
    let mut conn = db.acquire().await.unwrap();
    let code = codes::make(&mut conn, whose).await?;
    Ok(code.to_string())
}

/// A code that isn't `code`.
fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

async fn check(db: &PgPool, typed: &str) -> Checked {
    codes::check(db, &RAM, typed).await.unwrap()
}

/// As if the last code was sent a minute ago.
async fn wait_a_minute(db: &PgPool) {
    run(
        db,
        "UPDATE sys_email_codes SET sent_at = sent_at - interval '61 seconds'",
    )
    .await;
}

async fn expire(db: &PgPool) {
    run(db, "UPDATE sys_email_codes SET expires_at = now()").await;
}

async fn tries(db: &PgPool) -> i32 {
    sqlx::query_scalar("SELECT tries::int FROM sys_email_codes")
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_code_that_was_sent_works_once() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    assert!(code.len() == 6 && code.bytes().all(|c| c.is_ascii_digit()));
    assert_eq!(check(&pool, &format!(" {code}\n")).await, Checked::Right);
    assert_eq!(check(&pool, &code).await, Checked::Wrong);
    // The next one doesn't have to wait.
    let next = make(&pool, &RAM).await.unwrap();
    assert_eq!(check(&pool, &next).await, Checked::Right);
}

#[tokio::test]
async fn a_code_is_only_for_the_same_person_address_and_purpose() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    let nobody = For {
        user_id: None,
        ..RAM
    };
    let for_nobody = make(&pool, &nobody).await.unwrap();
    let others = [
        For {
            user_id: Some(2),
            ..RAM
        },
        For {
            email: "sita@example.com",
            ..RAM
        },
        For {
            purpose: "confirm",
            ..RAM
        },
    ];
    for other in &others {
        // Also when that one has a code of its own.
        assert_eq!(
            codes::check(&pool, other, &code).await.unwrap(),
            Checked::Wrong
        );
        let own = make(&pool, other).await.unwrap();
        if own != code {
            assert_eq!(
                codes::check(&pool, other, &code).await.unwrap(),
                Checked::Wrong
            );
        }
    }
    if for_nobody != code {
        assert_eq!(check(&pool, &for_nobody).await, Checked::Wrong);
    }
    let right = codes::check(&pool, &nobody, &for_nobody).await.unwrap();
    assert_eq!(right, Checked::Right);
    let same = For {
        email: " Ram@Example.COM ",
        ..RAM
    };
    assert_eq!(
        codes::check(&pool, &same, &code).await.unwrap(),
        Checked::Right
    );
}

#[tokio::test]
async fn five_tries() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    for _ in 0..5 {
        assert_eq!(check(&pool, &wrong(&code)).await, Checked::Wrong);
    }
    assert_eq!(check(&pool, &wrong(&code)).await, Checked::TooManyTries);
    assert_eq!(check(&pool, &code).await, Checked::TooManyTries);
    wait_a_minute(&pool).await;
    let refused = make(&pool, &RAM).await.unwrap_err();
    assert!(matches!(refused, NotMade::TooManyTries));

    expire(&pool).await;
    let code = make(&pool, &RAM).await.unwrap();
    assert_eq!(tries(&pool).await, 0);
    assert_eq!(check(&pool, &code).await, Checked::Right);
}

#[tokio::test]
async fn asking_again_gives_no_more_tries() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    for _ in 0..4 {
        check(&pool, &wrong(&code)).await;
    }
    wait_a_minute(&pool).await;
    let code = make(&pool, &RAM).await.unwrap();
    assert_eq!(check(&pool, &wrong(&code)).await, Checked::Wrong);
    assert_eq!(check(&pool, &code).await, Checked::TooManyTries);
}

#[tokio::test]
async fn only_the_newest_works() {
    let (_db, pool) = database().await;
    let first = make(&pool, &RAM).await.unwrap();
    let refused = make(&pool, &RAM).await.unwrap_err();
    assert!(matches!(refused, NotMade::TooSoon));

    wait_a_minute(&pool).await;
    let second = make(&pool, &RAM).await.unwrap();
    if first != second {
        assert_eq!(check(&pool, &first).await, Checked::Wrong);
    }
    assert_eq!(check(&pool, &second).await, Checked::Right);
}

#[tokio::test]
async fn asking_too_soon_leaves_the_first_one() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    assert!(matches!(make(&pool, &RAM).await, Err(NotMade::TooSoon)));
    assert_eq!(check(&pool, &code).await, Checked::Right);
}

/// A new code counts from when it was asked for, not from the first.
#[tokio::test]
async fn a_code_works_for_a_quarter_of_an_hour() {
    let (_db, pool) = database().await;
    let left = "SELECT extract(epoch FROM expires_at - now())::int FROM sys_email_codes";
    for _ in 0..2 {
        make(&pool, &RAM).await.unwrap();
        let left: i32 = sqlx::query_scalar(left).fetch_one(&pool).await.unwrap();
        assert!((895..=900).contains(&left), "{left}");
        run(
            &pool,
            "UPDATE sys_email_codes SET sent_at = sent_at - interval '10 minutes', \
             expires_at = expires_at - interval '10 minutes'",
        )
        .await;
    }
    let code = make(&pool, &RAM).await.unwrap();
    expire(&pool).await;
    assert_eq!(check(&pool, &code).await, Checked::Wrong);
}

#[tokio::test]
async fn guesses_at_the_same_time_all_count() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    let mut guesses = JoinSet::new();
    for _ in 0..20 {
        let (pool, typed) = (pool.clone(), wrong(&code));
        guesses.spawn(async move { check(&pool, &typed).await });
    }
    let answers = guesses.join_all().await;
    let count = |what| answers.iter().filter(|a| **a == what).count();
    assert_eq!(
        (count(Checked::Wrong), count(Checked::TooManyTries)),
        (5, 15)
    );
    assert_eq!(tries(&pool).await, 5);
}

#[tokio::test]
async fn the_right_code_at_the_same_time_works_once() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    let mut all = JoinSet::new();
    for _ in 0..10 {
        let (pool, code) = (pool.clone(), code.clone());
        all.spawn(async move { check(&pool, &code).await });
    }
    let answers = all.join_all().await;
    let right = answers.iter().filter(|a| **a == Checked::Right).count();
    assert_eq!(right, 1, "{answers:?}");
}

#[tokio::test]
async fn asked_twice_at_the_same_time_one_is_made() {
    let (_db, pool) = database().await;
    let mut all = JoinSet::new();
    for _ in 0..5 {
        let pool = pool.clone();
        all.spawn(async move { make(&pool, &RAM).await.ok() });
    }
    let made: Vec<_> = all.join_all().await.into_iter().flatten().collect();
    assert_eq!(made.len(), 1);
    assert_eq!(check(&pool, &made[0]).await, Checked::Right);
}

#[tokio::test]
async fn what_is_not_six_digits_counts_no_try() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    let long = "1".repeat(10_000);
    for typed in [
        "",
        "12345",
        "1234567",
        "abcdef",
        "12 456",
        "１２３４５６",
        &long,
    ] {
        assert_eq!(check(&pool, typed).await, Checked::Wrong);
    }
    assert_eq!(tries(&pool).await, 0);
    assert_eq!(check(&pool, &code).await, Checked::Right);
}

#[tokio::test]
async fn a_code_that_is_rolled_back_was_never_made() {
    let (_db, pool) = database().await;
    let mut tx = pool.begin().await.unwrap();
    let code = codes::make(&mut tx, &RAM).await.unwrap().to_string();
    tx.rollback().await.unwrap();
    assert_eq!(check(&pool, &code).await, Checked::Wrong);
    assert!(make(&pool, &RAM).await.is_ok());
}

#[tokio::test]
async fn purge_deletes_only_old_ones() {
    let (_db, pool) = database().await;
    make(&pool, &RAM).await.unwrap();
    make(
        &pool,
        &For {
            user_id: Some(2),
            ..RAM
        },
    )
    .await
    .unwrap();
    run(
        &pool,
        "UPDATE sys_email_codes SET expires_at = now() - make_interval( \
         hours => CASE WHEN user_id = 1 THEN 25 ELSE 23 END)",
    )
    .await;
    let day = Duration::from_secs(24 * 3600);
    assert_eq!(codes::purge(&pool, day).await.unwrap(), 1);
    let left: i64 = sqlx::query_scalar("SELECT user_id FROM sys_email_codes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 2);
}

#[tokio::test]
async fn no_code_is_stored() {
    let (_db, pool) = database().await;
    let code = make(&pool, &RAM).await.unwrap();
    // Times have digits too, and the hash may have the code's by chance.
    let row: (String, i32) =
        sqlx::query_as("SELECT code_hash, length(code_hash) FROM sys_email_codes")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.1, 64);
    assert_ne!(row.0, mainstay::token::hash_hex(&code));
}

#[tokio::test]
async fn an_error_says_nothing_about_the_person() {
    let (_db, pool) = database().await;
    run(&pool, "DROP TABLE sys_email_codes").await;
    let failed = make(&pool, &RAM).await.unwrap_err();
    assert!(matches!(failed, NotMade::Database(_)));
    for error in [failed, NotMade::TooSoon, NotMade::TooManyTries] {
        assert!(!format!("{error} {error:?}").contains("ram@"));
    }
}

#[tokio::test]
async fn the_table_is_the_one() {
    let (_db, pool) = database().await;
    table::assert_same(&pool, "sys_email_codes", codes::SQL).await;
}
