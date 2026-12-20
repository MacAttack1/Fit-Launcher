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

/// Inside the Flatpak, WebKit only paints properly when DMA-BUF rendering and
/// compositing are enabled *by Flatpak at launch* (confirmed on a Legion Go S:
/// `flatpak run --env=WEBKIT_DISABLE_DMABUF_RENDERER=0
/// --env=WEBKIT_DISABLE_COMPOSITING_MODE=0 ...` works; setting the variables
/// from inside the app does not, because WebKit's helper processes are started
/// by Flatpak with the sandbox's own environment).
///
/// The manifest sets both to 0. If a leftover `flatpak override` still turns
/// one of them off, relaunch through the host with exactly that command.
#[cfg(target_os = "linux")]
fn flatpak_render_guard() {
    const VARS: [&str; 2] = [
        "WEBKIT_DISABLE_DMABUF_RENDERER",
        "WEBKIT_DISABLE_COMPOSITING_MODE",
    ];
    let Some(app_id) = std::env::var("FLATPAK_ID").ok() else {
        return;
    };
    let bad = VARS
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|val| !val.is_empty() && val != "0"));
    if !bad || std::env::var_os("FITLAUNCHER_RELAUNCHED").is_some() {
        return;
    }
    eprintln!("WebKit rendering is disabled by a Flatpak override; relaunching with it enabled");
    let cmd = format!(
        "flatpak run --env=WEBKIT_DISABLE_DMABUF_RENDERER=0 --env=WEBKIT_DISABLE_COMPOSITING_MODE=0 \
         --env=FITLAUNCHER_RELAUNCHED=1 {app_id} >/dev/null 2>&1 &"
    );
    match std::process::Command::new("flatpak-spawn")
        .args(["--host", "sh", "-c", &cmd])
        .status()
    {
        Ok(st) if st.success() => std::process::exit(0),
        other => eprintln!("Relaunch failed ({other:?}); continuing"),
    }
}

#[tokio::main]
async fn main() {
    #[cfg(target_os = "linux")]
    flatpak_render_guard();
    init_logging();

    warn!("Starting application (bootstrap)");

    if let Err(e) = start_app().await {
        eprintln!("Failed to start application: {:#?}", e);
    }
}
