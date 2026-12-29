//! One-time codes sent by email: for a forgotten password, or to confirm that an address is somebody's.
//!
//! A code has six digits, works once and for 15 minutes, and allows five tries. Asking again makes
//! a new one, a minute later at the earliest: only the newest works, and the tries go on from
//! where they were.
//!
//! ```ignore
//! let whose = For { user_id: Some(user.id), email: &user.email, purpose: "reset-password" };
//! let mut tx = db.begin().await?;
//! let code = codes::make(&mut tx, &whose).await?;
//! outbox::queue(&mut tx, &…).await?; // an email with `code`
//! tx.commit().await?;
//! // … later, with what the person typed:
//! if codes::check(&db, &whose, &typed).await? == Checked::Right { … }
//! ```
//!
//! What the app must see to:
//!
//! - **An address without an account gets the same answers**, and as fast: when a code is asked for,
//!   and when one is typed. So call [`check`] for it too, with `user_id: None`, and give
//!   [`Checked::Wrong`] and [`Checked::TooManyTries`] one text.
//! - One visitor can ask and try only so often ([`crate::limit`]).
//! - **Anybody who knows an address can use up its tries**, again and again, so its owner can't use a
//!   code meanwhile. A limit for each visitor doesn't stop that. So other ways to sign in must not
//!   depend on codes.
//! - Somebody who never stops has 480 tries a day at one account: a chance of about 0.05 %. A limit
//!   for each account and day lowers it, but makes it easier to keep the owner out. Better, let
//!   somebody know when [`Checked::TooManyTries`] keeps coming.
//! - The email goes to the address in lowercase, as it is saved here, not as it was typed.
//!
//! The app copies [`SQL`] into a migration of its own; `mainstay_test::table::assert_same` checks it.
//! It calls [`purge`] now and then. Only a hash of a code is stored. That keeps it out of plain
//! sight and no more, as there are only a million codes: the short time and the few tries are
//! what protects it.

use std::{fmt, time::Duration};

use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

/// Makes the table. For a migration of the app.
pub const SQL: &str = include_str!("../sql/sys_email_codes.sql");

/// Whose code it is and what for. It works only for exactly the same.
#[derive(Clone, Copy)]
pub struct For<'a> {
    /// `None` for somebody without an account yet, such as one with an invite. Then `purpose` says
    /// which, or two invites to one address would share a code.
    pub user_id: Option<i64>,
    /// Letter case and spaces around it don't matter.
    pub email: &'a str,
    /// The app's own word.
    pub purpose: &'a str,
}

impl For<'_> {
    fn email(&self) -> String {
        self.email.trim().to_lowercase()
    }

    fn hash(&self, code: &str) -> String {
        let mut hash = Sha256::new();
        for part in [self.purpose, &self.email(), code] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        hex::encode(hash.finalize())
    }
}

/// The code, to be sent. It has no `Debug`, so that it doesn't end up in a log.
pub struct Code(String);

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why there is no new code.
///
/// Don't tell a visitor who isn't signed in: it would say that the address has an account.
#[derive(Debug, thiserror::Error)]
pub enum NotMade {
    #[error("a code was sent less than a minute ago")]
    TooSoon,
    /// Until the last code expires, at most 15 minutes. Then somebody can use them up again.
    #[error("too many wrong codes")]
    TooManyTries,
    #[error("saving a code failed")]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    /// It is used up now.
    Right,
    /// Or expired, used, or never sent.
    Wrong,
    /// The right one doesn't work any more either.
    ///
    /// Don't tell a visitor who isn't signed in: only an address with an account gets here.
    TooManyTries,
}

/// Makes a code, in the transaction that also queues its email.
pub async fn make(conn: &mut PgConnection, whose: &For<'_>) -> Result<Code, NotMade> {
    let code = format!("{:06}", rand::random_range(0..1_000_000));
    let email = whose.email();
    let made = sqlx::query(
        "INSERT INTO sys_email_codes AS c (user_id, email, purpose, code_hash, expires_at) \
         VALUES ($1, $2, $3, $4, now() + interval '15 minutes') \
         ON CONFLICT (user_id, email, purpose) DO UPDATE SET \
             code_hash = EXCLUDED.code_hash, \
             tries = CASE WHEN c.used_at IS NULL AND c.expires_at > now() THEN c.tries ELSE 0 END, \
             sent_at = now(), expires_at = EXCLUDED.expires_at, used_at = NULL \
         WHERE c.used_at IS NOT NULL OR c.expires_at <= now() \
            OR (c.tries < 5 AND c.sent_at <= now() - interval '1 minute')",
    )
    .bind(whose.user_id)
    .bind(&email)
    .bind(whose.purpose)
    .bind(whose.hash(&code))
    .execute(&mut *conn)
    .await?;
    if made.rows_affected() == 1 {
        return Ok(Code(code));
    }
    if out_of_tries(conn, whose, &email).await? {
        Err(NotMade::TooManyTries)
    } else {
        Err(NotMade::TooSoon)
    }
}

/// Counts a try and says whether `typed` is the code. The right one is used up by that.
///
/// It takes the pool and not a transaction, so that nothing can roll back the count.
/// Look at everything else first, such as whether a new password is long enough: if that is
/// refused afterwards, the code is gone.
pub async fn check(db: &PgPool, whose: &For<'_>, typed: &str) -> sqlx::Result<Checked> {
    let typed = typed.trim();
    if typed.len() != 6 || !typed.bytes().all(|c| c.is_ascii_digit()) {
        return Ok(Checked::Wrong);
    }
    let email = whose.email();
    // One statement: of tries at the same time, each sees the count of the one before.
    let right: Option<bool> = sqlx::query_scalar(
        "UPDATE sys_email_codes \
         SET tries = tries + 1, used_at = CASE WHEN code_hash = $4 THEN now() END \
         WHERE user_id IS NOT DISTINCT FROM $1 AND email = $2 AND purpose = $3 \
           AND used_at IS NULL AND expires_at > now() AND tries < 5 \
         RETURNING used_at IS NOT NULL",
    )
    .bind(whose.user_id)
    .bind(&email)
    .bind(whose.purpose)
    .bind(whose.hash(typed))
    .fetch_optional(db)
    .await?;
    Ok(match right {
        Some(true) => Checked::Right,
        Some(false) => Checked::Wrong,
        None if out_of_tries(&mut *db.acquire().await?, whose, &email).await? => {
            Checked::TooManyTries
        }
        None => Checked::Wrong,
    })
}

async fn out_of_tries(conn: &mut PgConnection, whose: &For<'_>, email: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM sys_email_codes \
         WHERE user_id IS NOT DISTINCT FROM $1 AND email = $2 AND purpose = $3 \
           AND used_at IS NULL AND expires_at > now() AND tries >= 5)",
    )
    .bind(whose.user_id)
    .bind(email)
    .bind(whose.purpose)
    .fetch_one(conn)
    .await
}

/// Deletes the codes that expired longer ago than `keep`, such as a day. Returns how many.
pub async fn purge(db: &PgPool, keep: Duration) -> sqlx::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM sys_email_codes WHERE expires_at < now() - make_interval(secs => $1)",
    )
    .bind(keep.as_secs_f64())
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}
