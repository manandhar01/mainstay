//! Test helpers for apps built on `mainstay`: a database per test, a client, and
//! with the feature `mail` a stand-in for a mail server.

mod client;
mod db;
#[cfg(feature = "mail")]
pub mod mail_server;

pub use client::{Client, Res};
pub use db::TestDb;
