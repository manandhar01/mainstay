//! Why something failed, in words that are safe for a log.
//!
//! An error's own text can hold a person's data: Postgres quotes the value it can't read, and
//! `serde_json` the one it didn't expect. So an error is told here by what can't hold any: its
//! kind, its code, the names of tables and constraints, and the texts an app marks as its own.
//!
//! [`Error`](crate::error::Error) and [`Workers`](crate::workers::Workers) log this way. An app
//! does the same in its own lines: `tracing::error!(error = %cause::of(&e), "sending bills")`,
//! never `%e`, `{e:#}` or `{e:?}`.

use std::{error::Error, io};

#[cfg(feature = "db")]
use sqlx::{
    error::DatabaseError,
    migrate::MigrateError,
    postgres::{PgDatabaseError, PgErrorPosition},
};

const LEFT_OUT: &str = "(text left out: it could hold a value)";

/// A text built at run time that may be logged. It is an error by itself, and a context:
/// `.with_context(|| Safe(format!("rates for {currency}")))`.
///
/// Only for a text in which every part is the app's own or public: a number of a row, a name
/// from the app's code, the day of a job, what a public data feed calls something. **Never for
/// anything a person typed, uploaded or is known by**, such as a name, an address, a search or
/// a file's name, and never for another error's text, which can quote any of those.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Safe(pub String);

/// An error for the log: what the app said it was doing, then the cause.
///
/// - A fixed text, `.context("saving a bill")` or `anyhow!("no answer")`, is kept, and so is one
///   marked [`Safe`]. Of several of the same sort only the outermost is: `anyhow` doesn't tell
///   the others from texts that aren't safe.
/// - A database error is told as by [`of_database`], at any depth.
/// - A failed migration is told by its number, with the database error if there is one.
/// - This crate's errors about settings, passwords, mail and a report's DSN keep their text, which
///   holds no value.
/// - An I/O or JSON error is told by its kind.
/// - Any other text is left out, and the line says so if nothing else tells the cause.
pub fn of(error: &anyhow::Error) -> String {
    let fixed = error.downcast_ref::<&'static str>();
    let safe = error.downcast_ref::<Safe>();
    let mut parts: Vec<String> = fixed.map(|text| text.to_string()).into_iter().collect();
    parts.extend(safe.map(|text| text.0.clone()));
    if parts.last() == Some(&error.to_string()) {
        // The marked one is the outermost.
        parts.reverse();
    }
    match error.chain().find_map(known) {
        // Already there, if it is the marked text itself.
        Some(cause) if parts.contains(&cause) => {}
        Some(cause) => parts.push(cause),
        None if error.chain().count() > parts.len() => parts.push(LEFT_OUT.into()),
        None => {}
    }
    parts.join(": ")
}

fn known(error: &(dyn Error + 'static)) -> Option<String> {
    #[cfg(feature = "db")]
    if let Some(e) = error.downcast_ref::<sqlx::Error>() {
        return Some(of_database(e));
    }
    #[cfg(feature = "db")]
    if let Some(e) = error.downcast_ref::<MigrateError>() {
        return of_migration(e);
    }
    // What is left of sqlx's error in one of an app's own that stands for it.
    #[cfg(feature = "db")]
    if let Some(e) = error.downcast_ref::<Box<dyn DatabaseError>>() {
        return Some(from_postgres(e.as_ref()));
    }
    // Before its own source: the texts around that are found only from here.
    #[cfg(feature = "http")]
    if let Some(crate::error::Error::Internal(e)) = error.downcast_ref() {
        return Some(of(e));
    }
    #[cfg(feature = "http")]
    if let Some(e) = error.downcast_ref::<serde_json::Error>() {
        return Some(of_json(e));
    }
    #[cfg(feature = "password")]
    if let Some(e) = error.downcast_ref::<crate::password::PasswordError>() {
        return Some(e.to_string());
    }
    #[cfg(feature = "mail")]
    if let Some(e) = error.downcast_ref::<crate::mail::Error>() {
        return Some(e.to_string());
    }
    #[cfg(feature = "mail")]
    if let Some(e) = error.downcast_ref::<crate::mail::Failed>() {
        return Some(e.to_string());
    }
    #[cfg(feature = "mail")]
    if let Some(e) = error.downcast_ref::<crate::mail::SettingsError>() {
        return Some(e.to_string());
    }
    #[cfg(feature = "report")]
    if let Some(e) = error.downcast_ref::<crate::report::DsnError>() {
        return Some(e.to_string());
    }
    if let Some(e) = error.downcast_ref::<Safe>() {
        return Some(e.0.clone());
    }
    if let Some(e) = error.downcast_ref::<crate::config::ConfigError>() {
        return Some(e.to_string());
    }
    let e = error.downcast_ref::<io::Error>()?;
    Some(format!("I/O error: {}", of_io(e)))
}

fn of_io(error: &io::Error) -> String {
    match error.kind() {
        // The system's own words; any other text can be from anywhere.
        _ if error.raw_os_error().is_some() => error.to_string(),
        // The standard library has no kind for it, only this text.
        _ if error.to_string().starts_with("failed to lookup address") => {
            "the host's name can't be looked up".into()
        }
        kind => kind.to_string(),
    }
}

#[cfg(feature = "http")]
fn of_json(error: &serde_json::Error) -> String {
    use serde_json::error::Category;
    let what = match error.classify() {
        Category::Data => "wrong form",
        Category::Syntax => "not JSON",
        Category::Eof => "cut off",
        Category::Io => "can't be read or written",
    };
    let (line, column) = (error.line(), error.column());
    format!("JSON error: {what} at line {line} column {column}")
}

/// A database error for the log, such as
/// `database error code=23505 table=bills constraint=bills_number_uq`: Postgres's SQLSTATE code
/// and the names it gives, or the kind of an error that isn't Postgres's.
///
/// Its message is never logged. For a column or a table that doesn't exist (42703, 42P01), the
/// name in it is, if it stood in the statement the app sent and is made of lowercase letters,
/// digits and `_`. It isn't when it came another way, such as `$1::regclass`, `RAISE` or SQL
/// built in the database: there it can be a value. **An app that writes what a person typed
/// into its SQL as a name can still get it logged**: use a fixed list of names instead.
#[cfg(feature = "db")]
pub fn of_database(error: &sqlx::Error) -> String {
    use sqlx::Error::*;
    let kind = match error {
        Database(e) => return from_postgres(e.as_ref()),
        Io(e) if e.kind() == io::ErrorKind::UnexpectedEof => "connection lost".into(),
        Io(e) => of_io(e),
        PoolTimedOut => "pool timed out".into(),
        PoolClosed => "pool closed".into(),
        RowNotFound => "row not found".into(),
        ColumnNotFound(_) | ColumnIndexOutOfBounds { .. } => "column not in the result".into(),
        TypeNotFound { .. } => "type not found".into(),
        ColumnDecode { .. } | Decode(_) => "a value can't be read into its type".into(),
        Encode(_) => "a value can't be sent".into(),
        InvalidArgument(_) => "invalid argument".into(),
        Configuration(_) => "wrong settings".into(),
        Tls(_) => "TLS".into(),
        Protocol(_) => "protocol".into(),
        WorkerCrashed => "worker crashed".into(),
        BeginFailed | InvalidSavePointStatement => "transaction not begun".into(),
        _ => "another kind".to_string(),
    };
    format!("database error: {kind}")
}

/// Of the others, some hold a text that can be from anywhere, and some an error that is told
/// by itself.
#[cfg(feature = "db")]
fn of_migration(error: &MigrateError) -> Option<String> {
    use MigrateError::*;
    match error {
        ExecuteMigration(e, number) => {
            Some(format!("migration {number} failed: {}", of_database(e)))
        }
        // Nothing but numbers in a fixed text.
        VersionMissing(_) | VersionMismatch(_) | VersionNotPresent(_) | VersionTooOld(..)
        | VersionTooNew(..) | Dirty(_) => Some(error.to_string()),
        _ => None,
    }
}

#[cfg(feature = "db")]
fn from_postgres(error: &dyn DatabaseError) -> String {
    let mut text = String::from("database error");
    let mut add = |name: &str, value: Option<&str>| {
        if let Some(value) = value {
            text += &format!(" {name}={value}");
        }
    };
    add("code", error.code().as_deref());
    match error.try_downcast_ref::<PgDatabaseError>() {
        Some(e) => {
            let (column, table) = missing(e);
            add("column", column);
            add("table", table);
            add("table", e.table());
            add("column", e.column());
            add("constraint", e.constraint());
        }
        None => {
            add("table", error.table());
            add("constraint", error.constraint());
        }
    }
    text
}

/// The column and the table that Postgres couldn't find, as the statement named them.
#[cfg(feature = "db")]
fn missing(error: &PgDatabaseError) -> (Option<&str>, Option<&str>) {
    const NOTHING: (Option<&str>, Option<&str>) = (None, None);
    // A statement run by a function has a position too, but in that statement.
    if !matches!(error.position(), Some(PgErrorPosition::Original(_))) {
        return NOTHING;
    }
    let message = error.message();
    // The parts of Postgres that look up the names of a statement. Others give these codes for
    // a name that was a value.
    let (column, table) = match (error.code(), error.routine()) {
        ("42703", Some("errorMissingColumn")) => {
            let name = message.strip_prefix("column ");
            (name.and_then(|m| m.strip_suffix(" does not exist")), None)
        }
        ("42703", Some("checkInsertTargets" | "transformUpdateTargetList")) => {
            let names = message.strip_prefix("column ");
            let names = names.and_then(|m| m.strip_suffix(" does not exist"));
            names.and_then(|m| m.split_once(" of relation ")).unzip()
        }
        ("42P01", Some("parserOpenTable")) => {
            let name = message.strip_prefix("relation ");
            (None, name.and_then(|m| m.strip_suffix(" does not exist")))
        }
        ("42P01", Some("errorMissingRTE")) => {
            let name = message.split_once("FROM-clause entry for table ");
            (None, name.map(|(_, name)| name))
        }
        _ => return NOTHING,
    };
    (column.and_then(plain), table.and_then(plain))
}

/// A name as an app writes it, without its quotes: `bills` or `public.bills`.
#[cfg(feature = "db")]
fn plain(name: &str) -> Option<&str> {
    let name = name.strip_prefix('"').unwrap_or(name);
    let name = name.strip_suffix('"').unwrap_or(name);
    let is_plain = |part: &str| {
        part.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            && part
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    name.split('.').all(is_plain).then_some(name)
}

/// Whether an error, or one it came from, says that the database can't be reached, so that the
/// same request can work a little later. For an `anyhow::Error`, pass `e.as_ref()`.
///
/// That is: no connection, or a lost one; a pool with none free in time, or closed; and
/// Postgres starting, stopping, crashed (57P03, 57P01, 57P02), out of connections (53300) or
/// reporting a broken one (08…). It isn't a wrong password or name of a database, which a
/// person has to put right, nor any other failed query.
///
/// **It doesn't prove that nothing was saved**: a connection can be lost after Postgres has
/// carried out a `COMMIT` and before it says so.
///
/// A pool that timed out or a lost connection isn't seen inside an app's own error that is
/// `#[error(transparent)]`, since that hides it.
#[cfg(feature = "db")]
pub fn database_unreachable(error: &(dyn Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(error) = next {
        if let Some(e) = error.downcast_ref::<sqlx::Error>() {
            return match e {
                sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => true,
                sqlx::Error::Database(e) => cant_serve(e.as_ref()),
                _ => false,
            };
        }
        if let Some(e) = error.downcast_ref::<Box<dyn DatabaseError>>() {
            return cant_serve(e.as_ref());
        }
        next = error.source();
    }
    false
}

#[cfg(feature = "db")]
fn cant_serve(error: &dyn DatabaseError) -> bool {
    error.code().is_some_and(|code| {
        matches!(code.as_ref(), "57P01" | "57P02" | "57P03" | "53300") || code.starts_with("08")
    })
}
