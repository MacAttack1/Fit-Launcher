//! Debrid service integrations. All providers return unified types.

pub mod commands;
pub mod deepbrid;
pub mod realdebrid;
pub mod torbox;
pub mod types;

pub use commands::*;
pub use deepbrid::DeepbridClient;
pub use realdebrid::RealDebridClient;
pub use torbox::TorBoxClient;
pub use types::*;
