//! Whether email works, for a log that something else watches: an email saying that email is
//! broken couldn't arrive.
//!
//! The app's worker signs in every so often, with [`Mailer::check`](super::Mailer::check),
//! hands the result to [`once`], logs [`Status::line`] and waits for [`pause`]. Signing in
//! isn't all: a server can let us in and take nothing, which only the app's own queue of
//! emails can tell.

use std::{fmt, time::Duration};

/// Between checks.
pub const EVERY: Duration = Duration::from_secs(600);
/// After a first failure, to see soon whether it was a hiccup.
pub const AGAIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Works,
    /// Emails can leave, but this is wrong.
    But(String),
    /// Why they can't.
    Fails(String),
}

impl Status {
    /// `<prefix> ok`, `<prefix> ok, but …` or `<prefix> failed: …`, always a single line.
    /// Log it at the same level whichever it is, or each check that fails is a new warning.
    pub fn line(&self, prefix: &str) -> String {
        let one_line = |text: &str| {
            let words = text.split(|c: char| c.is_whitespace() || c.is_control());
            let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
            words.join(" ")
        };
        match self {
            Self::Works => format!("{prefix} ok"),
            Self::But(what) => format!("{prefix} ok, but {}", one_line(what)),
            Self::Fails(why) => format!("{prefix} failed: {}", one_line(why)),
        }
    }
}

/// The app's queue of emails.
pub trait Queue {
    /// Whether the server refused emails and took none that was queued later.
    fn takes_nothing(&self) -> impl Future<Output = anyhow::Result<bool>> + Send;
    /// Makes what failed due now, not at its next turn hours later.
    fn try_again(&self) -> impl Future<Output = anyhow::Result<()>> + Send;
}

#[derive(Debug)]
pub struct Checked {
    pub status: Status,
    /// The queue couldn't be read or changed; `status` is then only about the sign-in.
    pub queue_error: Option<anyhow::Error>,
}

/// What one check found. `result` is what signing in said: a note if something is wrong all
/// the same, or why it failed: a [`mail::Error`](super::Error) as it is, whose words are safe for a
/// log. `signed_in` is whether the last one
/// worked, `None` at the start; this keeps it.
pub async fn once(
    signed_in: &mut Option<bool>,
    result: Result<Option<String>, impl fmt::Display>,
    queue: &impl Queue,
) -> Checked {
    let was_in = signed_in.replace(result.is_ok()) == Some(true);
    let status = match result {
        Ok(None) => Status::Works,
        Ok(Some(what)) => Status::But(what),
        Err(why) => {
            return Checked {
                status: Status::Fails(why.to_string()),
                queue_error: None,
            };
        }
    };
    let looked = async {
        // Just back: what failed before says nothing about now.
        let takes_nothing = was_in && queue.takes_nothing().await?;
        // While it takes nothing, only another try can show when that is over.
        if !was_in || takes_nothing {
            queue.try_again().await?;
        }
        anyhow::Ok(takes_nothing)
    };
    match looked.await {
        Ok(false) => Checked {
            status,
            queue_error: None,
        },
        Ok(true) => Checked {
            status: Status::Fails("the mail server signs in but doesn't take emails".into()),
            queue_error: None,
        },
        Err(e) => Checked {
            status,
            queue_error: Some(e),
        },
    }
}

/// How long to wait before the next check. `worked` is whether the last one did, `true` at
/// the start; this keeps it.
pub fn pause(worked: &mut bool, status: &Status) -> Duration {
    let works = !matches!(status, Status::Fails(_));
    let is_first_failure = std::mem::replace(worked, works) && !works;
    if is_first_failure { AGAIN } else { EVERY }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn the_line_is_always_one_line() {
        for (status, line) in [
            (Status::Works, "app:email ok"),
            (
                Status::But("the backup\nfails".into()),
                "app:email ok, but the backup fails",
            ),
            (
                Status::Fails("no answer:\r\n  timed\u{0}\u{85}out\u{1b}[31m\n".into()),
                "app:email failed: no answer: timed out [31m",
            ),
        ] {
            assert_eq!(status.line("app:email"), line);
        }
    }

    /// Writes down what it is asked.
    #[derive(Default)]
    struct Emails {
        takes_nothing: bool,
        unreadable: bool,
        locked: bool,
        asked: Mutex<Vec<&'static str>>,
    }

    impl Queue for Emails {
        async fn takes_nothing(&self) -> anyhow::Result<bool> {
            self.asked.lock().unwrap().push("takes nothing?");
            anyhow::ensure!(!self.unreadable, "unreadable");
            Ok(self.takes_nothing)
        }

        async fn try_again(&self) -> anyhow::Result<()> {
            self.asked.lock().unwrap().push("try again");
            anyhow::ensure!(!self.locked, "locked");
            Ok(())
        }
    }

    impl Emails {
        async fn check(
            &self,
            signed_in: &mut Option<bool>,
            result: Result<Option<String>, String>,
        ) -> (Status, Option<String>, Vec<&'static str>) {
            let checked = once(signed_in, result, self).await;
            let asked = std::mem::take(&mut *self.asked.lock().unwrap());
            let error = checked.queue_error.map(|e| e.to_string());
            (checked.status, error, asked)
        }
    }

    #[tokio::test]
    async fn what_failed_is_tried_again_when_the_server_is_back() {
        let emails = Emails {
            // Says nothing yet: what failed did so while it was away.
            takes_nothing: true,
            ..Emails::default()
        };
        for before in [None, Some(false)] {
            let mut signed_in = before;
            let found = emails.check(&mut signed_in, Ok(None)).await;
            assert_eq!(found, (Status::Works, None, vec!["try again"]));
            assert_eq!(signed_in, Some(true));
        }
    }

    #[tokio::test]
    async fn a_server_that_signs_in_and_takes_nothing_fails() {
        let mut signed_in = Some(true);
        let emails = Emails::default();
        let note = || Ok(Some("the backup fails".to_string()));
        let found = emails.check(&mut signed_in, note()).await;
        let but = Status::But("the backup fails".into());
        assert_eq!(found, (but, None, vec!["takes nothing?"]));

        let emails = Emails {
            takes_nothing: true,
            ..emails
        };
        let found = emails.check(&mut signed_in, note()).await;
        let fails = Status::Fails("the mail server signs in but doesn't take emails".into());
        // Only sending can show when that is over.
        assert_eq!(found, (fails, None, vec!["takes nothing?", "try again"]));
        assert_eq!(signed_in, Some(true));
    }

    #[tokio::test]
    async fn without_a_sign_in_the_queue_is_not_asked() {
        let mut signed_in = Some(true);
        let emails = Emails::default();
        let found = emails.check(&mut signed_in, Err("no answer".into())).await;
        assert_eq!(found, (Status::Fails("no answer".into()), None, vec![]));
        assert_eq!(signed_in, Some(false));
    }

    #[tokio::test]
    async fn a_queue_that_fails_leaves_the_result_of_the_sign_in() {
        let unreadable = Emails {
            unreadable: true,
            ..Emails::default()
        };
        let mut signed_in = Some(true);
        let (status, error, _) = unreadable.check(&mut signed_in, Ok(None)).await;
        assert_eq!((status, error), (Status::Works, Some("unreadable".into())));

        let locked = Emails {
            locked: true,
            takes_nothing: true,
            ..Emails::default()
        };
        let note = Ok(Some("the backup fails".to_string()));
        let (status, error, _) = locked.check(&mut signed_in, note).await;
        let but = Status::But("the backup fails".into());
        assert_eq!((status, error), (but, Some("locked".into())));
    }

    #[test]
    fn it_looks_again_soon_after_a_first_failure() {
        let mut worked = true;
        let fails = Status::Fails("no answer".into());
        let pauses = [
            &Status::Works,
            &fails,
            &fails,
            &Status::But("x".into()),
            &fails,
        ]
        .map(|status| pause(&mut worked, status).as_secs());
        assert_eq!(pauses, [600, 60, 600, 600, 60]);
    }
}
