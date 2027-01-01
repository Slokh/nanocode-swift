#![allow(clippy::missing_safety_doc)]

pub mod app;
mod approvals;
mod bridge;
mod capabilities;
mod catalog;
mod command;
mod config;
mod files;
mod hand;
mod mcp;
mod model;
mod payments;
mod plans;
mod runner;
mod sandbox;
mod session;
#[cfg(feature = "simulated-shell")]
mod shell;
#[cfg(not(feature = "simulated-shell"))]
#[path = "shell_none.rs"]
mod shell;
mod sqlite;
mod tools;
mod wallet;

pub use bridge::{Callback, Handle, nanocode_send, nanocode_start, nanocode_stop};

uniffi::setup_scaffolding!();
