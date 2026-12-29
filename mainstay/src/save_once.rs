//! A save that is sent again is recorded once.
//!
//! The answer to a save can be lost after the record was saved, and then somebody presses Save
//! again. So the client makes up a key for each new record and sends it with every try, as
//! `Idempotency-Key`. The key goes into a table of its own, `sys_saved_requests`, in the
//! transaction that adds the record: there is never one without the other, and a repeat always
//! knows what became of the first.
//!
//! ```ignore
//! let once = key.of(user_id, "invoice", &sent)?;
//! let mut tx = db.begin().await?;
//! if let Some(earlier) = once.claim(&mut tx).await? {
//!     return …; // `earlier.answer`, or that something else was saved with this key
//! }
//! // … add the record …
//! once.keep(&mut tx, &answer).await?;
//! tx.commit().await?;
//! ```
//!
//! The app copies [`SQL`] into a migration of its own; `mainstay_test::table::assert_same` checks it.
//! It calls [`purge`] now and then. Neither a key nor what was sent is stored or logged.

use std::time::Duration;

use axum::{extract::FromRequestParts, http::request::Parts};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

use crate::{error::Error, token};

/// Makes the table. For a migration of the app.
pub const SQL: &str = include_str!("../sql/sys_saved_requests.sql");

const HEADER: &str = "idempotency-key";
const BAD_KEY: &str = "Idempotency-Key must be 16 to 64 letters, digits, - or _";

/// The key a request came with, if any. Without one, everything is saved as often as it is sent.
///
/// It has no `Debug`, so that it doesn't end up in a log.
pub struct Key(Option<String>);

impl<S: Send + Sync> FromRequestParts<S> for Key {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Error> {
        let mut keys = parts.headers.get_all(HEADER).iter();
        let Some(key) = keys.next() else {
            return Ok(Self(None));
        };
        let plain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_');
        match key.to_str() {
            Ok(key)
                if (16..=64).contains(&key.len())
                    && key.bytes().all(plain)
                    && keys.next().is_none() =>
            {
                Ok(Self(Some(key.into())))
            }
            _ => Err(Error::BadRequest(BAD_KEY.into())),
        }
    }
}

impl Key {
    /// The key's SHA-256 in hex, as a table may have it: for what must work again with the same key
    /// but isn't a saved record, such as a new pair of tokens.
    pub fn hash(&self) -> Option<String> {
        self.0.as_deref().map(token::hash_hex)
    }

    /// `what` says what is saved and where, such as the kind of record. `sent` is everything that
    /// makes it the same record.
    pub fn of(self, user_id: i64, what: &str, sent: &impl Serialize) -> serde_json::Result<Once> {
        let Some(key) = self.0 else {
            return Ok(Once(None));
        };
        let sent = serde_json::to_vec(sent)?;
        // With the key, or likely contents could be tried out on the hash.
        let mut content = Sha256::new();
        for part in [key.as_bytes(), what.as_bytes(), &sent] {
            content.update((part.len() as u64).to_be_bytes());
            content.update(part);
        }
        Ok(Once(Some(Sent {
            user_id,
            key: token::hash_hex(&key),
            content: hex::encode(content.finalize()),
        })))
    }
}

/// A save that is recorded once, if it came with a key.
pub struct Once(Option<Sent>);

struct Sent {
    user_id: i64,
    /// Hashes, as the table has them.
    key: String,
    content: String,
}

/// What the client was told.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub status: u16,
    /// Not the whole response if that is large or may change: the record's id will do.
    pub response: Option<Value>,
}

/// What was saved with the same key.
#[derive(Debug, Clone, PartialEq)]
pub struct Earlier {
    /// `false` if something else was sent this time. That isn't saved, and the client must hear it.
    pub same: bool,
    /// `None` if the save was committed without [`Once::keep`].
    pub answer: Option<Answer>,
}

impl Once {
    /// First of all in the transaction that saves. `None` means go on, and [`Once::keep`] before the
    /// commit. `Some` means that this key has saved already: save nothing.
    ///
    /// While another transaction has the same key, it waits for that one's end. It needs the
    /// isolation level `READ COMMITTED`, which is Postgres's default.
    pub async fn claim(&self, conn: &mut PgConnection) -> sqlx::Result<Option<Earlier>> {
        let Some(sent) = &self.0 else {
            return Ok(None);
        };
        loop {
            let claimed = sqlx::query(
                "INSERT INTO sys_saved_requests (user_id, key_hash, content_hash) \
                 VALUES ($1, $2, $3) ON CONFLICT (user_id, key_hash) DO NOTHING",
            )
            .bind(sent.user_id)
            .bind(&sent.key)
            .bind(&sent.content)
            .execute(&mut *conn)
            .await?;
            if claimed.rows_affected() == 1 {
                return Ok(None);
            }
            if let Some(earlier) = self.earlier(conn).await? {
                return Ok(Some(earlier));
            }
            // Purged just now: claim it.
        }
    }

    /// Keeps the answer for the repeats, before the commit.
    ///
    /// It is an error without a [`Once::claim`] before it in the same transaction: a repeat would
    /// be saved again.
    pub async fn keep(&self, conn: &mut PgConnection, answer: &Answer) -> sqlx::Result<()> {
        let Some(sent) = &self.0 else {
            return Ok(());
        };
        let kept = sqlx::query(
            "UPDATE sys_saved_requests SET status = $3, response = $4 \
             WHERE user_id = $1 AND key_hash = $2",
        )
        .bind(sent.user_id)
        .bind(&sent.key)
        .bind(i32::from(answer.status))
        .bind(&answer.response)
        .execute(conn)
        .await?;
        if kept.rows_affected() == 0 {
            let why = "an answer to keep, but no claim before it";
            return Err(sqlx::Error::InvalidArgument(why.into()));
        }
        Ok(())
    }

    /// What this key has saved, without claiming it. For a save that is refused: perhaps it is only
    /// because the same one went through just before, such as a sale of what is now sold.
    ///
    /// Only after the rollback: in the transaction that claimed, it would find that claim.
    pub async fn earlier(&self, conn: &mut PgConnection) -> sqlx::Result<Option<Earlier>> {
        let Some(sent) = &self.0 else {
            return Ok(None);
        };
        let found: Option<(bool, Option<i32>, Option<Value>)> = sqlx::query_as(
            "SELECT content_hash = $3, status::int, response FROM sys_saved_requests \
             WHERE user_id = $1 AND key_hash = $2",
        )
        .bind(sent.user_id)
        .bind(&sent.key)
        .bind(&sent.content)
        .fetch_optional(conn)
        .await?;
        Ok(found.map(|(same, status, response)| Earlier {
            same,
            answer: status
                .and_then(|status| u16::try_from(status).ok())
                .map(|status| Answer { status, response }),
        }))
    }
}

/// Forgets the saves older than `keep`, such as a week: longer than somebody may leave a form open
/// and try again. Returns how many.
pub async fn purge(db: &PgPool, keep: Duration) -> sqlx::Result<u64> {
    let done = sqlx::query(
        "DELETE FROM sys_saved_requests WHERE created_at < now() - make_interval(secs => $1)",
    )
    .bind(keep.as_secs_f64())
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}
