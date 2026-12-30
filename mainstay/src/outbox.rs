//! Emails that wait to be sent, in a table of its own, `sys_email_outbox`.
//!
//! [`queue`] writes an email in the app's transaction, so it waits exactly if what it is about was
//! saved. The app starts the worker ([`Outbox::start`]) and passes in how to send one. A send that
//! fails is tried again with growing gaps ([`Schedule`]).
//!
//! The app copies [`SQL`] into a migration of its own; `mainstay_test::table::assert_same` checks it.
//!
//! **An email can come twice:** when a mail server took it but the app was stopped, or lost the
//! database, before that was saved.
//!
//! The content is wiped as soon as an email is sent or given up. The log names an email by its id
//! and kind, never by its address.

use std::{sync::Arc, time::Duration};

use serde::Serialize;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use tokio::{
    sync::Notify,
    time::{Instant, sleep, timeout},
};

use crate::{cause, serve::Stop, workers::Workers};

/// Makes the table. For a migration of the app.
pub const SQL: &str = include_str!("../sql/sys_email_outbox.sql");

const PURGE_EVERY: Duration = Duration::from_secs(3600);

/// An email to put into the outbox.
pub struct New<'a> {
    /// The app's own word for what it is. It goes to the log.
    pub kind: &'a str,
    pub to: &'a str,
    /// What the app needs to write the email.
    pub payload: &'a Value,
    /// After that it is given up instead of sent, as a code that no longer works.
    pub expires_in: Option<Duration>,
}

/// Puts an email into the outbox and returns its id. Call [`Outbox::wake`] after the commit, or it
/// waits until the worker looks again.
pub async fn queue(conn: &mut PgConnection, new: &New<'_>) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO sys_email_outbox (kind, to_address, payload, expires_at) \
         VALUES ($1, $2, $3, now() + make_interval(secs => $4)) RETURNING id",
    )
    .bind(new.kind)
    .bind(new.to)
    .bind(new.payload)
    .bind(new.expires_in.map(|d| d.as_secs_f64()))
    .fetch_one(conn)
    .await
}

/// Gives up what still waits for an address, whatever its capitals: of one kind, such as codes that
/// a newer one replaces, or of all. Returns how many.
pub async fn withdraw(conn: &mut PgConnection, kind: Option<&str>, to: &str) -> sqlx::Result<u64> {
    let done = sqlx::query(
        "UPDATE sys_email_outbox SET gave_up_at = now(), payload = NULL \
         WHERE lower(to_address) = lower($1) AND ($2::text IS NULL OR kind = $2) \
         AND sent_at IS NULL AND gave_up_at IS NULL",
    )
    .bind(to)
    .bind(kind)
    .execute(conn)
    .await?;
    Ok(done.rows_affected())
}

/// Deletes every row for an address, whatever its capitals: for an account that is erased. Returns
/// how many.
pub async fn forget(conn: &mut PgConnection, to: &str) -> sqlx::Result<u64> {
    let done = sqlx::query("DELETE FROM sys_email_outbox WHERE lower(to_address) = lower($1)")
        .bind(to)
        .execute(conn)
        .await?;
    Ok(done.rows_affected())
}

/// As [`forget`], but only what was queued longer ago than `age`: for an address that the account
/// had until then, and that may be somebody else's now.
pub async fn forget_older(conn: &mut PgConnection, to: &str, age: Duration) -> sqlx::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM sys_email_outbox WHERE lower(to_address) = lower($1) \
         AND created_at < now() - make_interval(secs => $2)",
    )
    .bind(to)
    .bind(age.as_secs_f64())
    .execute(conn)
    .await?;
    Ok(done.rows_affected())
}

/// An email whose turn it is. It has no `Debug`, since it holds the address and the content.
pub struct Due {
    pub id: i64,
    pub kind: String,
    pub to: String,
    pub payload: Value,
    /// Which try this is, from 1.
    pub attempts: i32,
}

/// Why an email wasn't sent.
pub struct NotSent {
    /// Goes to the log, by [`cause::of`].
    pub error: anyhow::Error,
    /// Goes to `last_error` only, so it may quote a mail server.
    pub own_words: String,
    /// `false` gives it up at once.
    pub try_again: bool,
}

/// When to try, and for how long.
#[derive(Debug, Clone)]
pub struct Schedule {
    /// From the start of a try to the next one. The last one repeats.
    pub gaps: Vec<Duration>,
    /// Tries before giving up.
    pub attempts: i32,
    /// The longest a send may take. Shorter than every gap, so that nobody else takes the email
    /// meanwhile.
    pub send_limit: Duration,
    /// How often the worker looks when nobody wakes it.
    pub look_every: Duration,
    /// How long the row of an email that was sent or given up stays.
    pub keep: Duration,
}

impl Default for Schedule {
    /// Eight tries in about 22 hours, 50 seconds for each; rows stay for 30 days.
    fn default() -> Self {
        const HOUR: u64 = 3600;
        let gaps = [60, 300, 900, HOUR, 3 * HOUR, 6 * HOUR, 12 * HOUR];
        Self {
            gaps: gaps.map(Duration::from_secs).to_vec(),
            attempts: 8,
            send_limit: Duration::from_secs(50),
            look_every: Duration::from_secs(60),
            keep: Duration::from_secs(30 * 24 * HOUR),
        }
    }
}

/// What a pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Pass {
    pub sent: usize,
    /// Tries that failed.
    pub failed: usize,
    /// Emails that won't be tried again: after a failure, or because they expired.
    pub gave_up: usize,
}

/// The outbox of an app. Clones share it.
#[derive(Clone)]
pub struct Outbox {
    db: PgPool,
    woken: Arc<Notify>,
    schedule: Arc<Schedule>,
}

impl Outbox {
    /// # Panics
    /// If the schedule has no gaps or no attempts, or if a send may take as long as a gap.
    pub fn new(db: PgPool, schedule: Schedule) -> Self {
        assert!(!schedule.gaps.is_empty(), "the outbox needs gaps");
        assert!(schedule.attempts > 0, "the outbox needs attempts");
        assert!(
            schedule.gaps.iter().all(|gap| schedule.send_limit < *gap),
            "a send must be shorter than every gap"
        );
        Self {
            db,
            woken: Arc::default(),
            schedule: Arc::new(schedule),
        }
    }

    /// Lets the worker look now. After the commit: it can't see the email before.
    pub fn wake(&self) {
        self.woken.notify_one();
    }

    /// Starts the worker "email outbox". It sends when woken and every so often, and deletes old
    /// rows.
    pub fn start<F, Fut>(&self, workers: &mut Workers, send: F)
    where
        F: Fn(Due) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Result<(), NotSent>> + Send + 'static,
    {
        let outbox = self.clone();
        workers.spawn("email outbox", move |stop| {
            let (outbox, send) = (outbox.clone(), send.clone());
            async move {
                outbox.run(&stop, send).await;
                Ok(())
            }
        });
    }

    async fn run<F, Fut>(&self, stop: &Stop, send: F)
    where
        F: Fn(Due) -> Fut,
        Fut: Future<Output = Result<(), NotSent>>,
    {
        let mut purged: Option<Instant> = None;
        while !stop.is_stopped() {
            // Not returned: the growing pauses of a worker that fails would hold up the emails.
            if let Err(e) = self.send_due(stop, &send).await {
                tracing::error!(error = %cause::of_database(&e), "sending from the email outbox failed");
            }
            if purged.is_none_or(|at| at.elapsed() >= PURGE_EVERY) {
                if let Err(e) = self.purge().await {
                    tracing::error!(error = %cause::of_database(&e), "clearing the email outbox failed");
                }
                purged = Some(Instant::now());
            }
            tokio::select! {
                () = stop.stopped() => {}
                () = self.woken.notified() => {}
                () = sleep(self.schedule.look_every) => {}
            }
        }
    }

    /// Sends what is due, one after the other, until nothing is or `stop`. Several may run at once.
    pub async fn send_due<F, Fut>(&self, stop: &Stop, send: F) -> sqlx::Result<Pass>
    where
        F: Fn(Due) -> Fut,
        Fut: Future<Output = Result<(), NotSent>>,
    {
        self.mark_cut_off().await?;
        let mut pass = Pass::default();
        while !stop.is_stopped() {
            pass.gave_up += self.give_up_over().await?;
            let Some((due, limit)) = self.take().await? else {
                break;
            };
            let (id, kind, attempts) = (due.id, due.kind.clone(), due.attempts);
            let sent = timeout(limit, send(due)).await.unwrap_or_else(|_| {
                const WHY: &str = "the send took too long";
                Err(NotSent {
                    error: anyhow::anyhow!(WHY),
                    own_words: WHY.into(),
                    try_again: true,
                })
            });
            match sent {
                Ok(()) => {
                    self.sent(id).await?;
                    tracing::info!(id, kind, attempts, "email sent");
                    pass.sent += 1;
                }
                Err(why) => {
                    let last = attempts >= self.schedule.attempts;
                    let give_up = last || !why.try_again;
                    self.failed(id, attempts, &why.own_words, give_up).await?;
                    let error = cause::of(&why.error);
                    if !give_up {
                        tracing::warn!(id, kind, attempts, %error, "email failed; will try again");
                    } else if why.try_again {
                        tracing::error!(id, kind, attempts, %error, "email failed; giving up");
                    } else {
                        tracing::warn!(id, kind, attempts, %error, "email failed; not tried again");
                    }
                    pass.failed += 1;
                    pass.gave_up += usize::from(give_up);
                }
            }
        }
        Ok(pass)
    }

    /// Marks tries as failed that ended without a word, because the app was stopped or `send`
    /// panicked, so that [`Outbox::retry_failed`] finds them. When they come again stays as it was.
    ///
    /// A try is over once the shortest gap has passed since it began: a send is shorter than that.
    /// What is due already is left to whoever takes it. Leaves out rows that somebody holds.
    async fn mark_cut_off(&self) -> sqlx::Result<()> {
        let shortest = self.schedule.gaps.iter().min().copied().unwrap_or_default();
        let done = sqlx::query(
            "UPDATE sys_email_outbox SET last_error = 'the try never ended' \
             WHERE id IN (SELECT id FROM sys_email_outbox \
                 WHERE sent_at IS NULL AND gave_up_at IS NULL \
                 AND attempts > 0 AND last_error IS NULL AND next_attempt_at > now() \
                 AND next_attempt_at - make_interval( \
                     secs => ($1::float8[])[LEAST(attempts, cardinality($1::float8[]))]) \
                     <= now() - make_interval(secs => $2) \
                 FOR UPDATE SKIP LOCKED)",
        )
        .bind(self.gaps())
        .bind(shortest.as_secs_f64())
        .execute(&self.db)
        .await?;
        let count = done.rows_affected();
        if count > 0 {
            tracing::warn!(count, "emails whose try never ended");
        }
        Ok(())
    }

    /// In seconds, for Postgres.
    fn gaps(&self) -> Vec<f64> {
        let gaps = self.schedule.gaps.iter();
        gaps.map(Duration::as_secs_f64).collect()
    }

    /// Gives up what expired, and what is due again after its last try: that one ended without a
    /// word, because the app was stopped or `send` panicked. Leaves out rows that somebody holds.
    async fn give_up_over(&self) -> sqlx::Result<usize> {
        let over: Vec<bool> = sqlx::query_scalar(
            "WITH over AS (SELECT id, COALESCE(expires_at <= now(), false) AS expired \
                 FROM sys_email_outbox WHERE sent_at IS NULL AND gave_up_at IS NULL \
                 AND (expires_at <= now() OR (attempts >= $1 AND next_attempt_at <= now())) \
                 FOR UPDATE SKIP LOCKED) \
             UPDATE sys_email_outbox o SET gave_up_at = now(), payload = NULL, \
                 last_error = CASE WHEN over.expired THEN 'expired before it was sent' \
                     ELSE 'the last try never ended' END \
             FROM over WHERE o.id = over.id RETURNING over.expired",
        )
        .bind(self.schedule.attempts)
        .fetch_all(&self.db)
        .await?;
        let expired = over.iter().filter(|expired| **expired).count();
        let cut_off = over.len() - expired;
        if expired > 0 {
            tracing::warn!(count = expired, "emails expired before they were sent");
        }
        if cut_off > 0 {
            tracing::error!(
                count = cut_off,
                "emails given up: their last try never ended"
            );
        }
        Ok(over.len())
    }

    /// The next email that is due, and how long its send may take.
    ///
    /// Only ever one: it is this sender's until the next try is due, and in a batch that time would
    /// run out for the later ones before their turn. No connection is held during the send.
    ///
    /// Without `last_error` as long as it is being sent, which `retry_failed` goes by.
    async fn take(&self) -> sqlx::Result<Option<(Due, Duration)>> {
        // With the seconds until it expires.
        type Taken = (i64, String, String, Value, i32, Option<f64>);
        let taken: Option<Taken> = sqlx::query_as(
            "UPDATE sys_email_outbox o SET attempts = o.attempts + 1, last_error = NULL, \
             next_attempt_at = now() + make_interval( \
                 secs => ($1::float8[])[LEAST(o.attempts + 1, cardinality($1::float8[]))]) \
             WHERE o.id = (SELECT id FROM sys_email_outbox \
                 WHERE sent_at IS NULL AND gave_up_at IS NULL AND next_attempt_at <= now() \
                 ORDER BY next_attempt_at, id LIMIT 1 FOR UPDATE SKIP LOCKED) \
             RETURNING o.id, o.kind, o.to_address, o.payload, o.attempts, \
                 extract(epoch FROM o.expires_at - now())::float8",
        )
        .bind(self.gaps())
        .fetch_optional(&self.db)
        .await?;
        Ok(taken.map(|(id, kind, to, payload, attempts, left)| {
            let due = Due {
                id,
                kind,
                to,
                payload,
                attempts,
            };
            let limit = self.schedule.send_limit;
            let left = left.map(|s| Duration::try_from_secs_f64(s).unwrap_or_default());
            (due, left.map_or(limit, |left| left.min(limit)))
        }))
    }

    /// Whatever happened to the row meanwhile: the email is out.
    async fn sent(&self, id: i64) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE sys_email_outbox SET sent_at = now(), gave_up_at = NULL, payload = NULL, \
             last_error = NULL WHERE id = $1",
        )
        .bind(id)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// Not if it was withdrawn meanwhile, or if another sender has taken it since.
    async fn failed(&self, id: i64, attempts: i32, why: &str, give_up: bool) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE sys_email_outbox SET last_error = $3, \
             gave_up_at = CASE WHEN $4 THEN now() END, \
             payload = CASE WHEN $4 THEN NULL ELSE payload END \
             WHERE id = $1 AND attempts = $2 AND sent_at IS NULL AND gave_up_at IS NULL",
        )
        .bind(id)
        .bind(attempts)
        // The one character that Postgres refuses in a text.
        .bind(why.replace('\0', ""))
        .bind(give_up)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    /// Makes what failed due now and wakes the worker, for when the mail server is back. Only emails
    /// queued `within` that time, such as a day, so that each is given up in the end: it is an
    /// extra try. One that is being sent stays with its sender; one whose try was cut off, as by a
    /// restart, counts as failed once the shortest gap has passed since. Returns how many.
    ///
    /// Don't do this with SQL of your own: `attempts` and `next_attempt_at` say whose an email is.
    pub async fn retry_failed(&self, within: Duration) -> sqlx::Result<u64> {
        self.mark_cut_off().await?;
        let done = sqlx::query(
            "UPDATE sys_email_outbox \
             SET next_attempt_at = now(), attempts = GREATEST(attempts - 1, 0) \
             WHERE sent_at IS NULL AND gave_up_at IS NULL AND last_error IS NOT NULL \
             AND created_at > now() - make_interval(secs => $1)",
        )
        .bind(within.as_secs_f64())
        .execute(&self.db)
        .await?;
        self.wake();
        Ok(done.rows_affected())
    }

    /// Deletes the rows of emails that were sent or given up longer ago than the schedule keeps
    /// them. Returns how many. The worker does it every hour.
    pub async fn purge(&self) -> sqlx::Result<u64> {
        let done = sqlx::query(
            "DELETE FROM sys_email_outbox \
             WHERE COALESCE(sent_at, gave_up_at) < now() - make_interval(secs => $1)",
        )
        .bind(self.schedule.keep.as_secs_f64())
        .execute(&self.db)
        .await?;
        Ok(done.rows_affected())
    }
}
