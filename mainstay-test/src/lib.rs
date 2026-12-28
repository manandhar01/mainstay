//! Test helpers for apps built on `mainstay`: a database per test, a client, with the
//! feature `mail` a stand-in for a mail server, and with `report` the error reports that
//! would have been sent.

mod client;
mod db;
#[cfg(feature = "mail")]
pub mod mail_server;
#[cfg(feature = "report")]
pub mod report;

pub use client::{Client, Res};
pub use db::TestDb;
