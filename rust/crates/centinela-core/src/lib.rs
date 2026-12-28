//! Pure, runtime-agnostic core for Centinela.
//!
//! No ambient filesystem, network, process, or environment I/O is permitted in this crate.

pub mod bridge;
pub mod hash;
pub mod language;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("failed to serialize canonical JSON: {0}")]
    Json(#[from] serde_json::Error),
}
