use std::{net::IpAddr, time::Duration};

use lettre::{
    Message,
    message::Mailbox,
    transport::smtp::{
        self,
        authentication::{Credentials, Mechanism},
        client::{AsyncSmtpConnection, TlsParameters},
        extension::ClientId,
    },
};
use serde::Deserialize;
use tokio::time::{Instant, timeout, timeout_at};

use super::Failed;
use crate::secret::Secret;

/// How long one address of the server may take to answer at all, before the next is tried.
const CONNECT: Duration = Duration::from_secs(10);

/// How long the server may take to answer the goodbye, which no longer matters.
pub(super) const GOODBYE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Encryption {
    /// It begins in the open and is encrypted before anything is said; port 587. An empty
    /// setting means this too.
    #[default]
    #[serde(alias = "")]
    Starttls,
    /// From the first byte; port 465.
    Tls,
    /// Never. Only for a mail server on this machine.
    None,
}

/// What the app calls its settings, so that an error can name them.
#[derive(Debug, Clone, Copy)]
pub struct Names {
    pub host: &'static str,
    pub encryption: &'static str,
    pub user: &'static str,
    pub password: &'static str,
    pub from: &'static str,
}

/// One mail server's settings. An empty text is as good as none.
#[derive(Debug, Clone, Copy)]
pub struct Settings<'a> {
    pub host: Option<&'a str>,
    pub port: u16,
    pub encryption: Encryption,
    pub user: Option<&'a str>,
    pub password: Option<&'a Secret>,
    /// The sender, such as `App <app@example.com>`.
    pub from: Option<&'a str>,
    pub names: Names,
}

/// It names the setting and never shows its value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("{0} must be only the name of the mail server, such as smtp.example.com")]
    Host(&'static str),
    #[error(
        "{0}=none sends the password and the emails unencrypted, so it is only for a mail \
         server on this machine"
    )]
    Unencrypted(&'static str),
    #[error("{user} and {password} belong together: set both, or neither")]
    HalfSignIn {
        user: &'static str,
        password: &'static str,
    },
    #[error("{from} is required when {host} is set")]
    NoSender {
        from: &'static str,
        host: &'static str,
    },
    #[error("{0} isn't an email address, such as App <app@example.com>")]
    Sender(&'static str),
    #[error("the encryption for the mail server in {0} can't be prepared")]
    Encryption(&'static str),
}

/// A mail server. Each send and each check has a connection of its own.
pub struct Server {
    host: String,
    port: u16,
    encryption: Encryption,
    tls: TlsParameters,
    credentials: Option<Credentials>,
    from: Mailbox,
    names: Names,
}

fn set(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

impl Server {
    /// `None` without a host.
    pub fn new(settings: &Settings<'_>) -> Result<Option<Self>, SettingsError> {
        let names = settings.names;
        let Some(host) = set(settings.host) else {
            return Ok(None);
        };
        // Such as smtp://… or one with a port, which would only fail later.
        let ip = host.parse::<IpAddr>();
        let is_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
        if ip.is_err() && !host.chars().all(is_name) {
            return Err(SettingsError::Host(names.host));
        }
        let is_here = host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback());
        if settings.encryption == Encryption::None && !is_here {
            return Err(SettingsError::Unencrypted(names.encryption));
        }
        let user = set(settings.user);
        let password = set(settings.password.map(Secret::expose));
        let credentials = match (user, password) {
            (Some(user), Some(password)) => Some(Credentials::new(user.into(), password.into())),
            (None, None) => None,
            _ => {
                return Err(SettingsError::HalfSignIn {
                    user: names.user,
                    password: names.password,
                });
            }
        };
        let from = set(settings.from).ok_or(SettingsError::NoSender {
            from: names.from,
            host: names.host,
        })?;
        Ok(Some(Self {
            host: host.into(),
            port: settings.port,
            encryption: settings.encryption,
            tls: TlsParameters::new(host.into())
                .map_err(|_| SettingsError::Encryption(names.host))?,
            credentials,
            from: from
                .parse()
                .map_err(|_| SettingsError::Sender(names.from))?,
            names,
        }))
    }

    /// Sends the email that `message` makes for this server's sender.
    ///
    /// `Ok` means that the server took it, in the time of `limit`. An error means that it
    /// probably didn't leave: a server that took it, but answers too late or never, can't
    /// be told from one that didn't. The goodbye comes after `limit`, takes a second at
    /// most, and changes nothing. So a time limit around this one has to be longer.
    pub async fn send<F>(&self, limit: Duration, message: F) -> Result<(), Failed>
    where
        F: Fn(&Mailbox) -> anyhow::Result<Message> + Send + Sync,
    {
        let end = Instant::now() + limit;
        let message = message(&self.from).map_err(|e| Failed::making(&e))?;
        let content = message.formatted();
        let mut conn = self.open(end).await?;
        in_time(end, conn.send(message.envelope(), &content))
            .await
            .map_err(|e| Failed::sending(e.as_ref()))?;
        say_goodbye(conn).await;
        Ok(())
    }

    /// Signs in and sends nothing. As with [`Server::send`], the goodbye comes after `limit`.
    pub async fn check(&self, limit: Duration) -> Result<(), Failed> {
        let conn = self.open(Instant::now() + limit).await?;
        say_goodbye(conn).await;
        Ok(())
    }

    /// A connection that is signed in. Dropping it closes it.
    async fn open(&self, end: Instant) -> Result<AsyncSmtpConnection, Failed> {
        in_time(end, self.connect())
            .await
            .map_err(|e| Failed::signing_in(e.as_ref(), &self.names))
    }

    /// Not with lettre's own transport: that waits without end for the answer to the
    /// goodbye, also after the server took the email.
    async fn connect(&self) -> Result<AsyncSmtpConnection, smtp::Error> {
        let hello = ClientId::default();
        let at_once = (self.encryption == Encryption::Tls).then(|| self.tls.clone());
        let server = (self.host.as_str(), self.port);
        let mut conn =
            AsyncSmtpConnection::connect_tokio1(server, Some(CONNECT), &hello, at_once, None)
                .await?;
        if self.encryption == Encryption::Starttls {
            // An error if the server doesn't offer it: nothing goes out unencrypted.
            conn.starttls(self.tls.clone(), &hello).await?;
        }
        if let Some(credentials) = &self.credentials {
            let ways = [Mechanism::Plain, Mechanism::Login];
            conn.auth(&ways, credentials).await?;
        }
        Ok(conn)
    }
}

async fn say_goodbye(mut conn: AsyncSmtpConnection) {
    let _ = timeout(GOODBYE, conn.abort()).await;
}

/// The error is `None` if it took too long.
async fn in_time<T>(
    end: Instant,
    work: impl Future<Output = Result<T, smtp::Error>>,
) -> Result<T, Option<smtp::Error>> {
    match timeout_at(end, work).await {
        Ok(done) => done.map_err(Some),
        Err(_) => Err(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: Names = Names {
        host: "SECOND_HOST",
        encryption: "SECOND_TLS",
        user: "SECOND_USER",
        password: "SECOND_PASSWORD",
        from: "SECOND_FROM",
    };

    fn settings(password: &Secret) -> Settings<'_> {
        Settings {
            host: Some("smtp.example.com"),
            port: 587,
            encryption: Encryption::Starttls,
            user: Some("marker"),
            password: Some(password),
            from: Some("App <app@example.com>"),
            names: NAMES,
        }
    }

    type Change = fn(&mut Settings<'_>);

    #[test]
    fn settings_that_do_not_fit_are_named_and_not_shown() {
        let password = Secret::new("marker");
        let cases: [(Change, &str); 11] = [
            (
                |s| s.host = Some("smtp://marker"),
                "SECOND_HOST must be only",
            ),
            (|s| s.host = Some("marker:587"), "SECOND_HOST must be only"),
            (|s| s.host = Some("marker "), "SECOND_HOST must be only"),
            (|s| s.encryption = Encryption::None, "SECOND_TLS=none sends"),
            (|s| s.user = None, "SECOND_USER and SECOND_PASSWORD belong"),
            (
                |s| s.user = Some(""),
                "SECOND_USER and SECOND_PASSWORD belong",
            ),
            (
                |s| s.password = None,
                "SECOND_USER and SECOND_PASSWORD belong",
            ),
            (
                |s| s.from = None,
                "SECOND_FROM is required when SECOND_HOST",
            ),
            (
                |s| s.from = Some(""),
                "SECOND_FROM is required when SECOND_HOST",
            ),
            (
                |s| s.from = Some("marker"),
                "SECOND_FROM isn't an email address",
            ),
            (
                |s| s.from = Some("App <marker>"),
                "SECOND_FROM isn't an email address",
            ),
        ];
        for (change, says) in cases {
            let mut settings = settings(&password);
            change(&mut settings);
            let Err(error) = Server::new(&settings) else {
                panic!("taken: {says}");
            };
            let text = error.to_string();
            assert!(text.starts_with(says), "{text}");
            assert!(!format!("{text} {error:?}").contains("marker"), "{text}");
        }
    }

    #[test]
    fn settings_that_fit_are_taken() {
        let password = Secret::new("marker");
        let empty = Secret::new("");
        assert!(Server::new(&settings(&password)).unwrap().is_some());
        for host in ["localhost", "127.0.0.1", "::1"] {
            let here = Settings {
                host: Some(host),
                encryption: Encryption::None,
                ..settings(&password)
            };
            assert!(Server::new(&here).unwrap().is_some(), "{host}");
        }
        let without_sign_in = Settings {
            user: Some(""),
            password: Some(&empty),
            ..settings(&password)
        };
        let server = Server::new(&without_sign_in).unwrap().unwrap();
        assert!(server.credentials.is_none());
    }

    #[test]
    fn there_is_none_without_a_host() {
        let password = Secret::new("marker");
        for host in [None, Some("")] {
            let none = Settings {
                host,
                from: None,
                ..settings(&password)
            };
            assert!(Server::new(&none).unwrap().is_none());
        }
    }

    #[test]
    fn the_encryption_is_read_from_a_setting() {
        for (text, encryption) in [
            ("", Encryption::Starttls),
            ("starttls", Encryption::Starttls),
            ("tls", Encryption::Tls),
            ("none", Encryption::None),
        ] {
            let read: Encryption = serde_json::from_value(text.into()).unwrap();
            assert_eq!(read, encryption, "{text}");
        }
        assert!(serde_json::from_str::<Encryption>(r#""ssl""#).is_err());
    }
}
