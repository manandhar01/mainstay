//! The settings for email, by the same names in every app.

use std::fmt;

use super::{Encryption, Mailer, Names, Server, Settings, SettingsError};
use crate::secret::Secret;

const MAIN: Names = Names {
    host: "SMTP_HOST",
    encryption: "SMTP_TLS",
    user: "SMTP_USER",
    password: "SMTP_PASS",
    from: "MAIL_FROM",
};
const MAIN_PORT: &str = "SMTP_PORT";

const BACKUP: Names = Names {
    host: "SMTP_BACKUP_HOST",
    encryption: "SMTP_BACKUP_TLS",
    user: "SMTP_BACKUP_USER",
    password: "SMTP_BACKUP_PASS",
    from: "SMTP_BACKUP_FROM",
};
const BACKUP_PORT: &str = "SMTP_BACKUP_PORT";

/// The mail server, and a second one for what the first doesn't take. Without a host there is
/// none.
///
/// An app whose settings come from [`config::from_vars`](crate::config::from_vars) leaves this
/// one out there (`#[serde(skip)]`) and fills it with [`MailConfig::from_vars`].
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct MailConfig {
    /// `SMTP_HOST`, `SMTP_PORT`, `SMTP_TLS`, `SMTP_USER`, `SMTP_PASS` and `MAIL_FROM`.
    pub main: ServerConfig,
    /// The same with `SMTP_BACKUP_` in front, the sender too.
    pub backup: ServerConfig,
}

#[derive(Clone)]
#[non_exhaustive]
pub struct ServerConfig {
    pub host: Option<String>,
    /// 587 if it isn't set.
    pub port: u16,
    /// `starttls`, `tls` or `none`; the first if it isn't set.
    pub encryption: Encryption,
    pub user: Option<String>,
    pub password: Option<Secret>,
    /// The sender, such as `App <app@example.com>`. A backup without one has the main server's.
    pub from: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: None,
            port: 587,
            encryption: Encryption::default(),
            user: None,
            password: None,
            from: None,
        }
    }
}

/// Without the host, the user and the sender: an app may print its settings to its log.
impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = f.debug_struct("ServerConfig");
        shown.field("is_set", &self.host.is_some());
        shown.field("port", &self.port);
        shown.field("encryption", &self.encryption);
        shown.finish_non_exhaustive()
    }
}

impl MailConfig {
    /// Every setting that is read, such as for a test that an app's container gets them all.
    pub const NAMES: [&'static str; 12] = [
        MAIN.host,
        MAIN_PORT,
        MAIN.encryption,
        MAIN.user,
        MAIN.password,
        MAIN.from,
        BACKUP.host,
        BACKUP_PORT,
        BACKUP.encryption,
        BACKUP.user,
        BACKUP.password,
        BACKUP.from,
    ];

    /// Pass `std::env::vars()`. A setting that is empty is as good as none, and spaces around one
    /// don't count, except in a password.
    ///
    /// It refuses only what can't be read. Whether the settings fit together is for
    /// [`MailConfig::mailer`]: call that at the start too, before anything is changed.
    pub fn from_vars(
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, SettingsError> {
        let vars: Vec<_> = vars.into_iter().collect();
        // In any case, as `config::from_vars` finds the others.
        let raw = |name: &str| {
            let found = vars.iter().find(|(key, _)| key.eq_ignore_ascii_case(name));
            found
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.trim().is_empty())
        };
        let text = |name| raw(name).map(|value| value.trim().to_string());
        let server = |names: Names, port: &'static str| {
            let default = ServerConfig::default();
            Ok(ServerConfig {
                host: text(names.host),
                port: match text(port).map(|number| number.parse()) {
                    None => default.port,
                    Some(Ok(number)) if number != 0 => number,
                    Some(_) => return Err(SettingsError::Port(port)),
                },
                encryption: match text(names.encryption).as_deref() {
                    None => default.encryption,
                    Some("starttls") => Encryption::Starttls,
                    Some("tls") => Encryption::Tls,
                    Some("none") => Encryption::None,
                    Some(_) => return Err(SettingsError::EncryptionName(names.encryption)),
                },
                user: text(names.user),
                password: raw(names.password).map(Secret::new),
                from: text(names.from),
            })
        };
        Ok(Self {
            main: server(MAIN, MAIN_PORT)?,
            backup: server(BACKUP, BACKUP_PORT)?,
        })
    }

    /// What sends the emails; `None` without a mail server.
    pub fn mailer(&self) -> Result<Option<Mailer>, SettingsError> {
        let set = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.is_empty());
        let Some(main) = self.main.server(self.main.from.as_deref(), MAIN)? else {
            if set(&self.backup.host) {
                return Err(SettingsError::OnlyBackup {
                    backup: BACKUP.host,
                    main: MAIN.host,
                });
            }
            return Ok(None);
        };
        let from = if set(&self.backup.from) {
            &self.backup.from
        } else {
            &self.main.from
        };
        let backup = self.backup.server(from.as_deref(), BACKUP)?;
        Ok(Some(Mailer::new(main, backup)))
    }
}

impl ServerConfig {
    fn server(&self, from: Option<&str>, names: Names) -> Result<Option<Server>, SettingsError> {
        Server::new(&Settings {
            host: self.host.as_deref(),
            port: self.port,
            encryption: self.encryption,
            user: self.user.as_deref(),
            password: self.password.as_ref(),
            from,
            names,
        })
    }
}
