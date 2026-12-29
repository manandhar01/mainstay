//! Test helpers for apps built on `mainstay`: a database per test, a client, and a check of a
//! table that belongs to a feature of `mainstay`. With the feature `mail` a stand-in for a mail
//! server, with `report` the error reports that would have been sent, and with `google` tokens as
//! Google signs them.

mod client;
mod db;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "mail")]
pub mod mail_server;
#[cfg(feature = "report")]
pub mod report;
pub mod table;

pub use client::{Client, Res};
pub use db::TestDb;
