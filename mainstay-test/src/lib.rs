//! Test helpers for apps built on `mainstay`: a database per test, and a client.

mod client;
mod db;

pub use client::{Client, Res};
pub use db::TestDb;
