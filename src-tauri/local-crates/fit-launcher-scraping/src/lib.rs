//! FitGirl Repacks scraping library.
//!
//! Provides game data scraping, caching, and search functionality.

pub mod az_list;
pub mod captcha;
pub mod commands;
pub mod db;
pub mod discovery;
pub mod errors;
pub mod parser;
pub mod scraping;
pub mod sitemap;
pub mod structs;

mod tests;
pub mod wordpress;
// Re-export commands for Tauri registration
pub use commands::*;

// Re-export commonly used types
pub use db::{SearchIndexEntry, hash_url};
pub use errors::ScrapingError;
pub use structs::Game;

/// Held by anything that rewrites the catalog (startup sync, "Rebuild index"),
/// so they run one after another instead of fighting over the database.
pub static CATALOG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

