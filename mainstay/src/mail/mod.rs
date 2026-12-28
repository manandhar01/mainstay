//! Sending email through a mail server.
//!
//! [`Server`] is one mail server; [`Mailer`] adds a second for what the first doesn't take.
//! [`check`] says whether email works. The app makes the email, as a [`lettre::Message`], and
//! keeps its texts, its queue and its settings struct.
//!
//! What a server says when it refuses something can quote the receiver, the email or the
//! password. So an error's `Display` and `Debug` hold only words from here, safe for a log,
//! and the server's own are in a method named after them.

pub mod check;
mod failed;
mod mailer;
mod server;

pub use failed::{At, Failed};
pub use mailer::{Error, Limits, Mailer, Via};
pub use server::{Encryption, Names, Server, Settings, SettingsError};
