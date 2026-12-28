//! Pure, runtime-agnostic core for Centinela.
//!
//! No ambient filesystem, network, process, or environment I/O is permitted in this crate.

pub mod bridge;
pub mod checks;
pub mod commands;
pub mod config;
pub mod core;
pub mod diff;
pub mod enrich;
pub mod event_policy;
pub mod glob;
pub mod hash;
pub mod hygiene;
pub mod language;
pub mod learnings;
pub mod lifecycle;
pub mod packs;
pub mod pricing;
pub mod regex_risk;
pub mod render;
pub mod run_event;
pub mod secrets;
pub mod template;
pub mod time_util;
pub mod walkthrough;
pub mod workflows;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("failed to serialize canonical JSON: {0}")]
    Json(#[from] serde_json::Error),
}
