#![allow(clippy::missing_safety_doc)]

mod accounts;
pub mod app;
pub mod bridge;
mod capabilities;
mod catalog;
mod command;
mod files;
mod hand;
mod mcp;
mod payments;
mod plans;
mod runner;
#[cfg(feature = "simulated-shell")]
mod shell;
#[cfg(not(feature = "simulated-shell"))]
#[path = "shell_none.rs"]
mod shell;
mod sqlite;
mod wallet;

pub use bridge::{Bridge, BridgeOutlet, start_bridge};

uniffi::setup_scaffolding!();
