//! In-app updates from this fork's GitHub releases.
//!
//! CI stamps each binary with its build number (`FITLAUNCHER_BUILD`, the same
//! number as the release tag `v<version>-build.<N>`). On startup the app asks
//! GitHub for the latest release; if its build number is higher it offers to
//! install it:
//! - Windows: downloads the NSIS `-setup.exe`, runs it silently, relaunches.
//! - Flatpak (SteamOS): downloads the `.flatpak` bundle and reinstalls it via
//!   the host's `flatpak`, then relaunches.
//!
//! Downloads come over HTTPS from GitHub and must match the SHA-256 digest
//! GitHub publishes for each release asset, or nothing is installed.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::{Type, specta};
use std::path::PathBuf;
use tauri::AppHandle;
use tracing::{info, warn};

const REPO: &str = "MacAttack1/Fit-Launcher";
const FLATPAK_ID: &str = "com.fitlauncher.carrotrub";

/// Build number this binary was made from; 0 for local/dev builds.
fn current_build() -> u32 {
    option_env!("FITLAUNCHER_BUILD")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Type)]
pub struct AppUpdateInfo {
    pub current_build: u32,
    pub latest_build: u32,
    pub tag: String,
    pub notes: String,
    /// False when there's no installable asset for this platform/packaging
    /// (e.g. a plain Linux binary): the UI should just link to the release.
    pub can_install: bool,
    pub release_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize, Clone)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    /// "sha256:<hex>", published by GitHub for each asset
    #[serde(default)]
    digest: Option<String>,
}

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

fn build_from_tag(tag: &str) -> Option<u32> {
    tag.rsplit_once("build.")?.1.parse().ok()
}

fn pick_asset(assets: &[GhAsset]) -> Option<GhAsset> {
    let wanted: fn(&str) -> bool = if cfg!(windows) {
        |n| n.ends_with("-setup.exe")
    } else if in_flatpak() {
        |n| n.ends_with(".flatpak")
    } else {
        return None;
    };
    assets.iter().find(|a| wanted(&a.name)).cloned()
}

async fn latest_release() -> Result<GhRelease, String> {
    reqwest::Client::new()
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("User-Agent", "fit-launcher-updater")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?
        .error_for_status()
        .map_err(|e| format!("GitHub returned an error: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Unexpected response from GitHub: {e}"))
}

/// Returns update details if a newer build is published, otherwise None.
#[tauri::command]
#[specta]
pub async fn app_check_update() -> Result<Option<AppUpdateInfo>, String> {
    let current = current_build();
    if current == 0 {
        info!("updater: dev build, skipping update check");
        return Ok(None);
    }
    let rel = latest_release().await?;
    let Some(latest) = build_from_tag(&rel.tag_name) else {
        return Ok(None);
    };
    if latest <= current {
        return Ok(None);
    }
    Ok(Some(AppUpdateInfo {
        current_build: current,
        latest_build: latest,
        can_install: pick_asset(&rel.assets).is_some(),
        notes: rel.body.unwrap_or_default(),
        tag: rel.tag_name,
        release_url: rel.html_url,
    }))
}

fn download_dir() -> PathBuf {
    if in_flatpak() {
        // must be visible to the host's `flatpak`; home is shared with the app
        directories::BaseDirs::new()
            .map(|b| b.home_dir().join(".cache").join("fit-launcher-update"))
            .unwrap_or_else(std::env::temp_dir)
    } else {
        std::env::temp_dir().join("fit-launcher-update")
    }
}

/// Download, verify and install the latest build, then restart the app.
#[tauri::command]
#[specta]
pub async fn app_install_update(app: AppHandle) -> Result<(), String> {
    let rel = latest_release().await?;
    let asset = pick_asset(&rel.assets)
        .ok_or("This release has no installer for this system")?;
    let expected = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_lowercase)
        .ok_or("GitHub didn't publish a checksum for this download, refusing to install")?;

    info!("updater: downloading {}", asset.browser_download_url);
    let bytes = reqwest::Client::new()
        .get(&asset.browser_download_url)
        .header("User-Agent", "fit-launcher-updater")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Download failed: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;

    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != expected {
        return Err(format!(
            "Download checksum mismatch (expected {expected}, got {actual}); not installing"
        ));
    }

    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(&asset.name);
    std::fs::write(&file, &bytes).map_err(|e| format!("Could not save update: {e}"))?;
    info!("updater: verified {} ({} bytes)", file.display(), bytes.len());

    install_and_restart(&app, &file)
}

#[cfg(windows)]
fn install_and_restart(app: &AppHandle, setup: &std::path::Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Wait for the silent installer, then start the (updated) app again.
    std::process::Command::new("cmd")
        .raw_arg(format!(
            "/C \"\"{}\" /S & start \"\" \"{}\"\"",
            setup.display(),
            exe.display()
        ))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Could not start installer: {e}"))?;
    crate::bootstrap::tray::QUITTING.store(true, std::sync::atomic::Ordering::Release);
    app.exit(0);
    Ok(())
}

#[cfg(not(windows))]
fn install_and_restart(app: &AppHandle, bundle: &std::path::Path) -> Result<(), String> {
    if !in_flatpak() {
        return Err("Automatic install is only supported for the Flatpak on Linux".into());
    }
    let out = std::process::Command::new("flatpak-spawn")
        .args(["--host", "flatpak", "install", "--user", "-y", "--noninteractive", "--reinstall"])
        .arg(bundle)
        .output()
        .map_err(|e| format!("Could not run flatpak on the host: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        warn!("updater: flatpak install failed: {err}");
        return Err(format!("flatpak install failed: {}", err.trim()));
    }
    let _ = std::fs::remove_file(bundle);

    // Relaunch the new version once this instance has exited.
    let _ = std::process::Command::new("flatpak-spawn")
        .args([
            "--host",
            "sh",
            "-c",
            &format!("sleep 2; flatpak run {FLATPAK_ID} >/dev/null 2>&1 &"),
        ])
        .spawn();
    crate::bootstrap::tray::QUITTING.store(true, std::sync::atomic::Ordering::Release);
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_build_tags() {
        assert_eq!(build_from_tag("v4.3.1-build.12"), Some(12));
        assert_eq!(build_from_tag("v4.3.1"), None);
        assert_eq!(build_from_tag("flatpak-diag"), None);
    }
}
