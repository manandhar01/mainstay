//! The email outbox against a real database, with a stand-in for the sending.

mod support;

use std::{
    future::pending,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::anyhow;
use mainstay::{
    outbox::{self, Due, New, NotSent, Outbox, Pass, Schedule},
    serve::Stop,
    workers::Workers,
};
use mainstay_test::{TestDb, table};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, migrate::Migrator};
use support::Log;
use tokio::time::{sleep, timeout};

static MIGRATOR: Migrator = sqlx::migrate!("tests/tables");

const TO: &str = "Me@example.com";
const WAITS: &str = "sent_at IS NULL AND gave_up_at IS NULL AND payload IS NOT NULL";
const SENT: &str = "sent_at IS NOT NULL AND gave_up_at IS NULL AND payload IS NULL";
const GIVEN_UP: &str = "sent_at IS NULL AND gave_up_at IS NOT NULL AND payload IS NULL";

async fn database() -> (TestDb, PgPool) {
    let db = TestDb::new("mstoutbox", &MIGRATOR).await;
    let pool = db.pool();
    (db, pool)
}

fn outbox(pool: &PgPool) -> Outbox {
    Outbox::new(pool.clone(), Schedule::default())
}

async fn queue_as(pool: &PgPool, kind: &str, to: &str, expires_in: Option<Duration>) -> i64 {
    let payload = json!({"code": "marker-content"});
    let new = New {
        kind,
        to,
        payload: &payload,
        expires_in,
    };
    let mut conn = pool.acquire().await.unwrap();
    outbox::queue(&mut conn, &new).await.unwrap()
}

async fn queue(pool: &PgPool) -> i64 {
    queue_as(pool, "code", TO, None).await
}

/// Whether the row is as `condition` says.
async fn is(pool: &PgPool, id: i64, condition: &str) -> bool {
    let sql = format!("SELECT COALESCE({condition}, false) FROM sys_email_outbox WHERE id = $1");
    let found = sqlx::query_scalar(AssertSqlSafe(sql)).bind(id);
    found.fetch_one(pool).await.unwrap()
}

async fn set(pool: &PgPool, change: &str) {
    let sql = format!("UPDATE sys_email_outbox SET {change}");
    sqlx::query(AssertSqlSafe(sql)).execute(pool).await.unwrap();
}

async fn make_due(pool: &PgPool) {
    set(pool, "next_attempt_at = now()").await;
}

fn refused(try_again: bool) -> NotSent {
    NotSent {
        error: anyhow!("the mail server is away"),
        own_words: "550 <me@example.com> marker-words".into(),
        try_again,
    }
}

async fn works(_: Due) -> Result<(), NotSent> {
    Ok(())
}

async fn fails(_: Due) -> Result<(), NotSent> {
    Err(refused(true))
}

fn pass(sent: usize, failed: usize, gave_up: usize) -> Pass {
    Pass {
        sent,
        failed,
        gave_up,
    }
}

#[tokio::test]
async fn the_copy_is_the_table() {
    let (_db, pool) = database().await;
    table::assert_same(&pool, "sys_email_outbox", outbox::SQL).await;
}

#[tokio::test]
async fn queued_in_a_transaction() {
    let (_db, pool) = database().await;
    let payload = json!({"code": 123});
    let new = New {
        kind: "code",
        to: TO,
        payload: &payload,
        expires_in: None,
    };
    let outbox = outbox(&pool);

    let mut tx = pool.begin().await.unwrap();
    outbox::queue(&mut tx, &new).await.unwrap();
    tx.rollback().await.unwrap();
    let none = outbox.send_due(&Stop::new(), works).await.unwrap();
    assert_eq!(none, Pass::default());

    let mut tx = pool.begin().await.unwrap();
    let id = outbox::queue(&mut tx, &new).await.unwrap();
    tx.commit().await.unwrap();
    let got: Mutex<Vec<Due>> = Mutex::default();
    let send = async |due: Due| {
        got.lock().unwrap().push(due);
        Ok(())
    };
    let done = outbox.send_due(&Stop::new(), send).await.unwrap();
    assert_eq!(done, pass(1, 0, 0));
    let got = got.into_inner().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].id, got[0].attempts), (id, 1));
    assert_eq!((got[0].kind.as_str(), got[0].to.as_str()), ("code", TO));
    assert_eq!(got[0].payload, payload);
    assert!(is(&pool, id, SENT).await);
}

#[tokio::test]
async fn tries_again_with_growing_gaps() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let outbox = Outbox::new(
        pool.clone(),
        Schedule {
            gaps: vec![Duration::from_secs(100), Duration::from_secs(200)],
            attempts: 3,
            ..Schedule::default()
        },
    );
    for gap in [100, 200] {
        let done = outbox.send_due(&Stop::new(), fails).await.unwrap();
        assert_eq!(done, pass(0, 1, 0));
        let about = format!(
            "next_attempt_at - now() BETWEEN interval '{} s' AND interval '{gap} s'",
            gap - 20
        );
        assert!(is(&pool, id, &about).await, "{gap}");
        assert!(is(&pool, id, WAITS).await);
        // Not before its turn.
        let done = outbox.send_due(&Stop::new(), works).await.unwrap();
        assert_eq!(done, Pass::default());
        make_due(&pool).await;
    }
    let done = outbox.send_due(&Stop::new(), fails).await.unwrap();
    assert_eq!(done, pass(0, 1, 1));
    assert!(is(&pool, id, GIVEN_UP).await);
    let words = "last_error = '550 <me@example.com> marker-words'";
    assert!(is(&pool, id, words).await);
}

#[tokio::test]
async fn a_success_clears_the_last_error() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let outbox = outbox(&pool);
    outbox.send_due(&Stop::new(), fails).await.unwrap();
    make_due(&pool).await;
    outbox.send_due(&Stop::new(), works).await.unwrap();
    assert!(is(&pool, id, SENT).await && is(&pool, id, "last_error IS NULL").await);
}

#[tokio::test]
async fn try_again_false_gives_up_at_once() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let send = async |_: Due| Err(refused(false));
    let done = outbox(&pool).send_due(&Stop::new(), send).await.unwrap();
    assert_eq!(done, pass(0, 1, 1));
    assert!(is(&pool, id, GIVEN_UP).await);
}

#[tokio::test]
async fn expired_is_never_sent() {
    let (_db, pool) = database().await;
    let id = queue_as(&pool, "code", TO, Some(Duration::from_secs(600))).await;
    set(&pool, "expires_at = now() - interval '1 s'").await;
    let send = async |_: Due| panic!("sent though expired");
    let done = outbox(&pool).send_due(&Stop::new(), send).await.unwrap();
    assert_eq!(done, pass(0, 0, 1));
    assert!(is(&pool, id, GIVEN_UP).await);
}

#[tokio::test]
async fn expiry_cuts_off_a_send() {
    let (_db, pool) = database().await;
    let id = queue_as(&pool, "code", TO, Some(Duration::from_secs(1))).await;
    let outbox = outbox(&pool);
    let send = async |_: Due| pending().await;
    let stop = Stop::new();
    let done = timeout(Duration::from_secs(5), outbox.send_due(&stop, send)).await;
    assert_eq!(done.expect("cut off").unwrap().failed, 1);
    sleep(Duration::from_millis(100)).await;
    outbox.send_due(&stop, works).await.unwrap();
    assert!(is(&pool, id, GIVEN_UP).await);
}

#[tokio::test]
async fn a_send_that_never_ends_is_cut_off() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let outbox = Outbox::new(
        pool.clone(),
        Schedule {
            send_limit: Duration::from_millis(100),
            ..Schedule::default()
        },
    );
    let send = async |_: Due| pending().await;
    let done = outbox.send_due(&Stop::new(), send).await.unwrap();
    assert_eq!(done, pass(0, 1, 0));
    assert!(is(&pool, id, WAITS).await && is(&pool, id, "last_error IS NOT NULL").await);
}

#[tokio::test]
async fn two_senders_share_the_work() {
    let (_db, pool) = database().await;
    let mut ids = Vec::new();
    for _ in 0..10 {
        ids.push(queue(&pool).await);
    }
    let sent = Mutex::new(Vec::new());
    let send = async |due: Due| {
        sent.lock().unwrap().push(due.id);
        sleep(Duration::from_millis(20)).await;
        Ok(())
    };
    let (outbox, stop) = (outbox(&pool), Stop::new());
    let (a, b) = tokio::join!(outbox.send_due(&stop, send), outbox.send_due(&stop, send));
    let (a, b) = (a.unwrap().sent, b.unwrap().sent);
    assert!(a > 0 && b > 0, "{a} and {b}");
    let mut sent = sent.into_inner().unwrap();
    sent.sort_unstable();
    assert_eq!(sent, ids);
}

async fn withdraw_all(pool: &PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    let count = outbox::withdraw(&mut conn, None, TO).await.unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn withdrawn_while_sending_stays_given_up() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let send = async |_: Due| {
        withdraw_all(&pool).await;
        Err(refused(true))
    };
    let outbox = outbox(&pool);
    outbox.send_due(&Stop::new(), send).await.unwrap();
    assert!(is(&pool, id, GIVEN_UP).await);
    make_due(&pool).await;
    let done = outbox.send_due(&Stop::new(), works).await.unwrap();
    assert_eq!(done, Pass::default());
}

#[tokio::test]
async fn withdrawn_while_sending_but_sent() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let send = async |_: Due| {
        withdraw_all(&pool).await;
        Ok(())
    };
    let done = outbox(&pool).send_due(&Stop::new(), send).await.unwrap();
    assert_eq!(done, pass(1, 0, 0));
    assert!(is(&pool, id, SENT).await);
}

#[tokio::test]
async fn a_late_failure_changes_nothing() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    // Last try or not: the email is another sender's by now.
    for try_again in [true, false] {
        let send = async |_: Due| {
            set(&pool, "attempts = attempts + 1").await;
            Err(refused(try_again))
        };
        make_due(&pool).await;
        outbox(&pool).send_due(&Stop::new(), send).await.unwrap();
        assert!(is(&pool, id, WAITS).await && is(&pool, id, "last_error IS NULL").await);
    }
}

#[tokio::test]
async fn taken_but_not_sent_comes_again() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let (outbox, stop) = (outbox(&pool), Stop::new());
    let cut_off = outbox.send_due(&stop, async |_: Due| pending().await);
    timeout(Duration::from_millis(500), cut_off)
        .await
        .unwrap_err();
    assert!(is(&pool, id, "attempts = 1").await);
    // As long as it may still be the other's.
    let done = outbox.send_due(&stop, works).await.unwrap();
    assert_eq!(done, Pass::default());
    make_due(&pool).await;
    let done = outbox.send_due(&stop, works).await.unwrap();
    assert_eq!(done, pass(1, 0, 0));
}

/// Those that end without a word: the app was killed, or `send` panicked.
#[tokio::test]
async fn tries_that_never_ended_count_too() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let schedule = Schedule {
        attempts: 2,
        ..Schedule::default()
    };
    let (outbox, stop) = (Outbox::new(pool.clone(), schedule), Stop::new());
    for _ in 0..2 {
        let cut_off = outbox.send_due(&stop, async |_: Due| pending().await);
        timeout(Duration::from_millis(500), cut_off)
            .await
            .unwrap_err();
        // The last one may still be going on.
        let done = outbox.send_due(&stop, works).await.unwrap();
        assert_eq!(done, Pass::default());
        make_due(&pool).await;
    }
    let done = outbox.send_due(&stop, works).await.unwrap();
    assert_eq!(done, pass(0, 0, 1));
    assert!(is(&pool, id, GIVEN_UP).await);
}

#[tokio::test]
async fn words_that_postgres_refuses_are_kept_without_them() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let send = async |_: Due| {
        Err(NotSent {
            own_words: "550\0 no".into(),
            ..refused(false)
        })
    };
    outbox(&pool).send_due(&Stop::new(), send).await.unwrap();
    assert!(is(&pool, id, GIVEN_UP).await && is(&pool, id, "last_error = '550 no'").await);
}

/// The mail server is back.
#[tokio::test]
async fn retry_failed_makes_only_failed_emails_due() {
    let (_db, pool) = database().await;
    let outbox = outbox(&pool);
    let day = Duration::from_secs(24 * 3600);
    let (failed, old) = (queue(&pool).await, queue(&pool).await);
    outbox.send_due(&Stop::new(), fails).await.unwrap();
    let ages =
        format!("created_at = now() - make_interval(days => CASE id WHEN {old} THEN 2 ELSE 0 END)");
    set(&pool, &ages).await;
    let fresh = queue(&pool).await;
    assert_eq!(outbox.retry_failed(day).await.unwrap(), 1);
    // An extra try: a server that comes and goes doesn't use them up.
    let due = "next_attempt_at <= now() AND attempts = 0";
    assert!(is(&pool, failed, due).await);
    assert!(is(&pool, old, "next_attempt_at > now() AND attempts = 1").await);
    assert!(is(&pool, fresh, due).await);
}

#[tokio::test]
async fn retry_failed_leaves_one_that_is_being_sent() {
    let (_db, pool) = database().await;
    let id = queue(&pool).await;
    let outbox = outbox(&pool);
    let stop = Stop::new();
    outbox.send_due(&stop, fails).await.unwrap();
    make_due(&pool).await;
    let send = async |_: Due| {
        let day = Duration::from_secs(24 * 3600);
        assert_eq!(outbox.retry_failed(day).await.unwrap(), 0);
        let done = outbox.send_due(&stop, works).await.unwrap();
        assert_eq!(done, Pass::default());
        Err(refused(false))
    };
    outbox.send_due(&stop, send).await.unwrap();
    assert!(is(&pool, id, GIVEN_UP).await);
}

/// An email whose seventh try was cut off, as by a restart, `ago` seconds after it began. The next
/// one is 12 hours after that beginning.
async fn cut_off(pool: &PgPool, ago: u32) -> i64 {
    let id = queue(pool).await;
    set(pool, "attempts = 6").await;
    let (outbox, stop) = (outbox(pool), Stop::new());
    let sending = outbox.send_due(&stop, async |_: Due| pending().await);
    timeout(Duration::from_millis(500), sending)
        .await
        .unwrap_err();
    let earlier = format!("next_attempt_at = next_attempt_at - interval '{ago} s'");
    set(pool, &earlier).await;
    assert!(is(pool, id, "attempts = 7 AND last_error IS NULL").await);
    id
}

#[tokio::test]
async fn retry_failed_takes_a_try_that_was_cut_off() {
    let (_db, pool) = database().await;
    let id = cut_off(&pool, 60).await;
    let day = Duration::from_secs(24 * 3600);
    assert_eq!(outbox(&pool).retry_failed(day).await.unwrap(), 1);
    assert!(is(&pool, id, "next_attempt_at <= now() AND attempts = 6").await);
}

#[tokio::test]
async fn retry_failed_leaves_a_try_that_may_still_go_on() {
    let (_db, pool) = database().await;
    let id = cut_off(&pool, 45).await;
    let day = Duration::from_secs(24 * 3600);
    assert_eq!(outbox(&pool).retry_failed(day).await.unwrap(), 0);
    assert!(is(&pool, id, "attempts = 7 AND last_error IS NULL").await);
}

#[tokio::test]
async fn a_pass_marks_a_try_that_was_cut_off_as_failed() {
    let (_db, pool) = database().await;
    let id = cut_off(&pool, 60).await;
    let done = outbox(&pool).send_due(&Stop::new(), works).await.unwrap();
    // Its next try is still when it was.
    assert_eq!(done, Pass::default());
    assert!(is(&pool, id, WAITS).await);
    assert!(is(&pool, id, "last_error = 'the try never ended'").await);
    assert!(is(&pool, id, "next_attempt_at > now() + interval '11 hours'").await);
}

#[tokio::test]
async fn an_open_withdrawal_holds_up_nobody_else() {
    let (_db, pool) = database().await;
    let expired = queue_as(&pool, "code", TO, Some(Duration::ZERO)).await;
    let other = queue_as(&pool, "code", "you@example.com", None).await;
    let mut tx = pool.begin().await.unwrap();
    outbox::withdraw(&mut tx, None, TO).await.unwrap();
    let (outbox, stop) = (outbox(&pool), Stop::new());
    let done = timeout(Duration::from_secs(3), outbox.send_due(&stop, works)).await;
    assert_eq!(done.expect("not held up").unwrap(), pass(1, 0, 0));
    tx.commit().await.unwrap();
    assert!(is(&pool, other, SENT).await && is(&pool, expired, GIVEN_UP).await);
}

#[tokio::test]
async fn stop_ends_the_pass() {
    let (_db, pool) = database().await;
    let (first, second) = (queue(&pool).await, queue(&pool).await);
    let stop = Stop::new();
    let send = async |_: Due| {
        stop.stop();
        Ok(())
    };
    let done = outbox(&pool).send_due(&stop, send).await.unwrap();
    assert_eq!(done, pass(1, 0, 0));
    assert!(is(&pool, first, SENT).await);
    assert!(is(&pool, second, WAITS).await && is(&pool, second, "attempts = 0").await);
}

#[tokio::test]
async fn withdraw_leaves_other_kinds_and_addresses() {
    let (_db, pool) = database().await;
    let code = queue_as(&pool, "code", TO, None).await;
    let news = queue_as(&pool, "news", TO, None).await;
    let other = queue_as(&pool, "code", "you@example.com", None).await;
    let mut conn = pool.acquire().await.unwrap();
    // Whatever the capitals, as `forget`.
    let to = "me@EXAMPLE.com";
    let count = outbox::withdraw(&mut conn, Some("code"), to).await.unwrap();
    assert_eq!(count, 1);
    assert!(is(&pool, code, GIVEN_UP).await);
    assert!(is(&pool, news, WAITS).await && is(&pool, other, WAITS).await);
}

#[tokio::test]
async fn forget_ignores_capitals() {
    let (_db, pool) = database().await;
    queue(&pool).await;
    outbox(&pool).send_due(&Stop::new(), works).await.unwrap();
    queue(&pool).await;
    let other = queue_as(&pool, "code", "you@example.com", None).await;
    let mut conn = pool.acquire().await.unwrap();
    let count = outbox::forget(&mut conn, "ME@example.com").await.unwrap();
    assert_eq!(count, 2);
    assert!(is(&pool, other, WAITS).await);
}

#[tokio::test]
async fn forget_older_spares_the_newer() {
    let (_db, pool) = database().await;
    queue(&pool).await;
    set(&pool, "created_at = now() - interval '3 days'").await;
    let newer = queue(&pool).await;
    let hour = format!(
        "created_at = CASE WHEN id = {newer} THEN now() - interval '1 hour' ELSE created_at END"
    );
    set(&pool, &hour).await;
    let other = queue_as(&pool, "code", "you@example.com", None).await;
    let mut conn = pool.acquire().await.unwrap();
    let day = Duration::from_secs(24 * 3600);
    let count = outbox::forget_older(&mut conn, "ME@example.com", day).await;
    assert_eq!(count.unwrap(), 1);
    assert!(is(&pool, newer, WAITS).await && is(&pool, other, WAITS).await);
}

#[tokio::test]
async fn purge_spares_the_waiting() {
    let (_db, pool) = database().await;
    let old = queue(&pool).await;
    let recent = queue(&pool).await;
    let outbox = outbox(&pool);
    outbox.send_due(&Stop::new(), works).await.unwrap();
    let days = format!(
        "sent_at = now() - make_interval(days => CASE WHEN id = {old} THEN 31 ELSE 29 END)"
    );
    set(&pool, &days).await;
    let waiting = queue(&pool).await;
    set(&pool, "created_at = now() - interval '31 days'").await;
    assert_eq!(outbox.purge().await.unwrap(), 1);
    assert!(is(&pool, recent, SENT).await && is(&pool, waiting, WAITS).await);
}

#[tokio::test]
async fn the_worker_sends_when_woken() {
    let (_db, pool) = database().await;
    let outbox = Outbox::new(
        pool.clone(),
        Schedule {
            look_every: Duration::from_secs(3600),
            ..Schedule::default()
        },
    );
    let mut workers = Workers::new();
    let sent = Arc::new(tokio::sync::Notify::new());
    let tell = sent.clone();
    outbox.start(&mut workers, move |_| {
        let tell = tell.clone();
        async move {
            tell.notify_one();
            Ok(())
        }
    });
    // Its first look finds nothing.
    sleep(Duration::from_millis(300)).await;
    queue(&pool).await;
    outbox.wake();
    let started = Instant::now();
    timeout(Duration::from_secs(5), sent.notified())
        .await
        .expect("sent soon");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(workers.stop(Duration::from_secs(5)).await.is_empty());
}

#[tokio::test]
async fn the_log_has_no_address_or_content() {
    let (_db, pool) = database().await;
    let outbox = outbox(&pool);
    let (log, _guard) = Log::start();
    let id = queue(&pool).await;
    outbox.send_due(&Stop::new(), fails).await.unwrap();
    make_due(&pool).await;
    outbox.send_due(&Stop::new(), works).await.unwrap();
    queue(&pool).await;
    set(&pool, "attempts = 7").await;
    outbox.send_due(&Stop::new(), fails).await.unwrap();
    queue(&pool).await;
    let send = async |_: Due| Err(refused(false));
    outbox.send_due(&Stop::new(), send).await.unwrap();
    queue_as(&pool, "code", TO, Some(Duration::ZERO)).await;
    outbox.send_due(&Stop::new(), works).await.unwrap();

    let text = log.text();
    let line = |level: &str, part: &str| {
        let found = log.lines(level).iter().any(|l| l.contains(part));
        assert!(found, "no {level} with {part:?} in: {text}");
    };
    line("INFO", "email sent");
    line("INFO", &format!("id={id}"));
    line("WARN", "will try again");
    line("WARN", "expired");
    line("ERROR", "giving up");
    assert_eq!(log.lines("ERROR").len(), 1, "{text}");
    for private in ["example.com", "marker"] {
        assert!(!text.contains(private), "{private} is in: {text}");
    }
}

#[tokio::test]
#[should_panic(expected = "shorter than every gap")]
async fn a_send_as_long_as_a_gap_panics() {
    let pool = PgPool::connect_lazy("postgres://x@localhost/x").unwrap();
    let gaps = vec![Duration::from_secs(60), Duration::from_secs(50)];
    Outbox::new(
        pool,
        Schedule {
            gaps,
            ..Schedule::default()
        },
    );
}
