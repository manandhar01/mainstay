//! Shared parts for self-hosted axum and Postgres apps. Each module works on plain
//! values and stands alone; nothing is on by default and nothing starts by itself.

#[cfg(feature = "bs")]
pub mod bs;
#[cfg(any(feature = "http", feature = "server"))]
pub mod cause;
#[cfg(feature = "http")]
pub mod client_ip;
#[cfg(feature = "codes")]
pub mod codes;
pub mod config;
#[cfg(feature = "http")]
pub mod cookie;
#[cfg(feature = "http")]
pub mod csrf;
#[cfg(feature = "http")]
pub mod error;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "db")]
pub mod health;
#[cfg(feature = "http")]
pub mod json;
pub mod limit;
#[cfg(feature = "http")]
pub mod list;
#[cfg(feature = "mail")]
pub mod mail;
#[cfg(feature = "outbox")]
pub mod outbox;
#[cfg(feature = "password")]
pub mod password;
pub mod patch;
#[cfg(feature = "report")]
pub mod report;
#[cfg(feature = "save-once")]
pub mod save_once;
pub mod secret;
#[cfg(feature = "server")]
pub mod serve;
pub mod token;
#[cfg(feature = "http")]
pub mod web;
#[cfg(feature = "server")]
pub mod workers;
