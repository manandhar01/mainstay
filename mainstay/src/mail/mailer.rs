use std::{
    fmt,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use lettre::{Message, message::Mailbox};

use super::{At, Failed, Server, server::GOODBYE};

/// Which server an email may go through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Via {
    /// The main one, and the backup if that doesn't take it.
    Either,
    /// Only this one, such as for an email that tests it.
    Main,
    Backup,
}

/// How long each step may take.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// A send when there is only one server.
    pub alone: Duration,
    /// A send through the first of two, so that one that never answers leaves time for the
    /// other.
    pub first: Duration,
    /// A send through the second.
    pub second: Duration,
    /// A check. Both servers are checked at once.
    pub check: Duration,
    /// After the main server failed, the backup goes first for this long: a batch of emails
    /// shouldn't wait `first` for each.
    pub skip_main: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            alone: Duration::from_secs(45),
            first: Duration::from_secs(20),
            second: Duration::from_secs(25),
            check: Duration::from_secs(40),
            skip_main: Duration::from_secs(120),
        }
    }
}

impl Limits {
    /// The longest that [`Mailer::send`] takes, whichever server goes first, with the
    /// goodbye. A time limit around it has to be longer: a shorter one could undo an email
    /// that was taken.
    pub fn longest_send(&self) -> Duration {
        // Only the server that took the email gets a goodbye after its limit.
        self.alone.max(self.first + self.second) + GOODBYE
    }
}

/// Why no server took an email, or none let us in.
///
/// `Display` and `Debug` are safe for a log, as with [`Failed`].
#[derive(Debug, Clone)]
pub struct Error {
    main: Option<Failed>,
    backup: Option<Failed>,
}

impl Error {
    /// Why the main server didn't take it or let us in; `None` if it wasn't asked.
    pub fn main(&self) -> Option<&Failed> {
        self.main.as_ref()
    }

    /// The same of the backup; `None` if it wasn't asked, or there is none.
    pub fn backup(&self) -> Option<&Failed> {
        self.backup.as_ref()
    }

    /// What the servers said, which can quote the receiver, the email or the password: not
    /// for a log.
    pub fn own_words(&self) -> String {
        self.each(Failed::own_words)
    }

    fn each<'a>(&'a self, text: impl Fn(&'a Failed) -> &'a str) -> String {
        match (&self.main, &self.backup) {
            (Some(main), Some(backup)) => {
                format!("{}; the backup too: {}", text(main), text(backup))
            }
            (Some(one), None) | (None, Some(one)) => text(one).into(),
            (None, None) => "there is no backup mail server".into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.each(Failed::safe))
    }
}

impl std::error::Error for Error {}

/// One of the two, and when the last email it was given failed; none when it was taken.
struct Route {
    server: Server,
    failed: Mutex<Option<Instant>>,
}

impl Route {
    fn new(server: Server) -> Self {
        let failed = Mutex::new(None);
        Self { server, failed }
    }

    fn failed(&self) -> Option<Instant> {
        *self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn send<F>(&self, limit: Duration, message: &F) -> Result<(), Failed>
    where
        F: Fn(&Mailbox) -> anyhow::Result<Message> + Send + Sync,
    {
        let result = self.server.send(limit, message).await;
        // An email that can't be made says nothing about the server.
        if !matches!(&result, Err(failed) if failed.at() == At::Message) {
            *self.failed.lock().unwrap_or_else(PoisonError::into_inner) =
                result.is_err().then(Instant::now);
        }
        result
    }
}

/// Sends through the main mail server, and through the backup, if there is one, what the
/// main one doesn't take.
pub struct Mailer {
    main: Route,
    backup: Option<Route>,
    limits: Limits,
}

impl Mailer {
    pub fn new(main: Server, backup: Option<Server>) -> Self {
        Self {
            main: Route::new(main),
            backup: backup.map(Route::new),
            limits: Limits::default(),
        }
    }

    pub fn with_limits(self, limits: Limits) -> Self {
        Self { limits, ..self }
    }

    pub fn has_backup(&self) -> bool {
        self.backup.is_some()
    }

    /// Sends the email that `message` makes, for the sender of each server that is asked.
    /// `Ok` and an error mean the same as in [`Server::send`]; it takes
    /// [`Limits::longest_send`] at most.
    pub async fn send<F>(&self, via: Via, message: F) -> Result<(), Error>
    where
        F: Fn(&Mailbox) -> anyhow::Result<Message> + Send + Sync,
    {
        let Limits { first, second, .. } = self.limits;
        let main_failed = |main| Error {
            main: Some(main),
            backup: None,
        };
        let (main, backup) = match (via, &self.backup) {
            (Via::Either, Some(backup)) => (&self.main, backup),
            (Via::Either | Via::Main, _) => {
                let sent = self.main.send(self.limits.alone, &message).await;
                return sent.map_err(main_failed);
            }
            (Via::Backup, backup) => {
                let mut error = Error {
                    main: None,
                    backup: None,
                };
                if let Some(backup) = backup {
                    let Err(failed) = backup.send(self.limits.alone, &message).await else {
                        return Ok(());
                    };
                    error.backup = Some(failed);
                }
                return Err(error);
            }
        };
        let main_is_down = main
            .failed()
            .is_some_and(|at| at.elapsed() < self.limits.skip_main);
        let (main, backup) = if main_is_down {
            let Err(backup) = backup.send(first, &message).await else {
                return Ok(());
            };
            let Err(main) = main.send(second, &message).await else {
                tracing::warn!(error = %backup, "the backup mail server didn't take an email, so it went through the main one");
                return Ok(());
            };
            (main, backup)
        } else {
            let Err(main) = main.send(first, &message).await else {
                return Ok(());
            };
            let Err(backup) = backup.send(second, &message).await else {
                tracing::warn!(error = %main, "the main mail server didn't take an email, so it went through the backup one");
                return Ok(());
            };
            (main, backup)
        };
        Err(Error {
            main: Some(main),
            backup: Some(backup),
        })
    }

    /// Signs in to each server and sends nothing. It works while one of them does, and says
    /// so when the other doesn't, or didn't take the last email it was given.
    pub async fn check(&self) -> Result<Option<String>, Error> {
        let limit = self.limits.check;
        let Some(backup) = &self.backup else {
            let checked = self.main.server.check(limit).await;
            return checked.map(|()| None).map_err(|main| Error {
                main: Some(main),
                backup: None,
            });
        };
        let (main_check, backup_check) =
            tokio::join!(self.main.server.check(limit), backup.server.check(limit));
        let main_note = match &main_check {
            Err(e) => Some(format!(
                "the main mail server fails, so emails go through the backup: {e}"
            )),
            Ok(()) => (self.main.failed())
                .map(|_| "the main mail server didn't take the last email".into()),
        };
        let backup_note = match &backup_check {
            Err(e) => Some(format!("the backup mail server fails: {e}")),
            Ok(()) => (backup.failed())
                .map(|_| "the backup mail server didn't take the last email".into()),
        };
        if let (Err(main), Err(backup)) = (main_check, backup_check) {
            return Err(Error {
                main: Some(main),
                backup: Some(backup),
            });
        }
        let notes: Vec<String> = main_note.into_iter().chain(backup_note).collect();
        Ok((!notes.is_empty()).then(|| notes.join("; ")))
    }
}
