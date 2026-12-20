// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
pub mod utils;

pub mod bootstrap;
pub(crate) mod game_info;
pub(crate) mod image_colors;
pub(crate) mod self_update;

use crate::bootstrap::{init_logging, start_app};
use tracing::warn;

pub use crate::game_info::*;
pub use crate::image_colors::*;
pub use crate::utils::*;

#[tokio::main]
async fn main() {
    // Inside the Flatpak, WebKit must keep DMA-BUF rendering and compositing on:
    // with either disabled, UI elements only paint while hovered (seen on a
    // Legion Go S). Force them on so a stale `flatpak override` can't break it.
    if std::env::var_os("FLATPAK_ID").is_some() {
        // SAFETY: first thing in main, before any WebKit/GTK threads exist.
        unsafe {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "0");
            std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "0");
        }
    }
    init_logging();

    warn!("Starting application (bootstrap)");

    if let Err(e) = start_app().await {
        eprintln!("Failed to start application: {:#?}", e);
    }
}
