//! Windows uses WinCred
//! Linux uses both keyutils and secret service, falling back to a private
//! file (mode 0600) when no secret service is running (common on SteamOS /
//! inside the Flatpak when KDE Wallet is off)
//! macOS uses Keychain

use crate::debrid::DebridProvider;
use keyring::Entry;
use serde::{Deserialize, Serialize};
use specta::Type;
use tracing::info;

const SERVICE_NAME: &str = "fit-launcher";

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CredentialStatus {
    pub provider: DebridProvider,
    pub has_credential: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CredentialInfo {
    pub configured_providers: Vec<DebridProvider>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, thiserror::Error)]
pub enum CredentialError {
    #[error("Keyring error: {0}")]
    KeyringError(String),

    #[error("Credential not found")]
    NotFound,
}

fn key_name(provider: DebridProvider) -> String {
    format!("debrid-{}", provider.to_string().to_lowercase())
}

fn entry_for(provider: DebridProvider) -> Result<Entry, CredentialError> {
    Entry::new(SERVICE_NAME, &key_name(provider))
        .map_err(|e| CredentialError::KeyringError(e.to_string()))
}

/// The OS keyring isn't there at all (vs. just not having this key).
fn keyring_unavailable(e: &keyring::Error) -> bool {
    matches!(
        e,
        keyring::Error::PlatformFailure(_) | keyring::Error::NoStorageAccess(_)
    )
}

#[cfg(not(windows))]
mod file_store {
    //! Fallback when no secret service is available. Stored as JSON in the
    //! app's config dir with 0600 permissions (inside the Flatpak that dir is
    //! private to the app).
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("fit-launcher").join("credentials.json")
    }

    fn load() -> BTreeMap<String, String> {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(map: &BTreeMap<String, String>) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&p)?;
        f.write_all(serde_json::to_string_pretty(map)?.as_bytes())?;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))
    }

    pub fn get(key: &str) -> Option<String> {
        load().get(key).cloned()
    }

    pub fn set(key: &str, value: &str) -> std::io::Result<()> {
        let mut map = load();
        map.insert(key.to_string(), value.to_string());
        save(&map)
    }

    pub fn remove(key: &str) -> std::io::Result<bool> {
        let mut map = load();
        let had = map.remove(key).is_some();
        if had {
            save(&map)?;
        }
        Ok(had)
    }
}

pub fn store(provider: DebridProvider, api_key: &str) -> Result<(), CredentialError> {
    match entry_for(provider)?.set_password(api_key) {
        Ok(()) => {
            info!("Stored API key for {:?}", provider);
            Ok(())
        }
        #[cfg(not(windows))]
        Err(e) if keyring_unavailable(&e) => {
            tracing::warn!("Keyring unavailable ({e}); storing {:?} key in private file", provider);
            file_store::set(&key_name(provider), api_key)
                .map_err(|io| CredentialError::KeyringError(format!("{e}; file fallback failed: {io}")))
        }
        Err(e) => Err(CredentialError::KeyringError(e.to_string())),
    }
}

pub fn get(provider: DebridProvider) -> Result<String, CredentialError> {
    match entry_for(provider)?.get_password() {
        Ok(v) => Ok(v),
        #[cfg(not(windows))]
        Err(e) if matches!(e, keyring::Error::NoEntry) || keyring_unavailable(&e) => {
            // nothing saved in either place reads as "not found" for the UI
            file_store::get(&key_name(provider)).ok_or(CredentialError::NotFound)
        }
        Err(keyring::Error::NoEntry) => Err(CredentialError::NotFound),
        Err(e) => Err(CredentialError::KeyringError(e.to_string())),
    }
}

pub fn exists(provider: DebridProvider) -> bool {
    get(provider).is_ok()
}

pub fn remove(provider: DebridProvider) -> Result<(), CredentialError> {
    let keyring_result = entry_for(provider)?.delete_credential();
    #[cfg(not(windows))]
    let removed_file = file_store::remove(&key_name(provider)).unwrap_or(false);
    #[cfg(windows)]
    let removed_file = false;

    match keyring_result {
        Ok(()) => {}
        Err(keyring::Error::NoEntry) if removed_file => {}
        Err(e) if keyring_unavailable(&e) && removed_file => {}
        Err(e) => return Err(CredentialError::KeyringError(e.to_string())),
    }
    info!("Removed API key for {:?}", provider);
    Ok(())
}

pub fn list_configured() -> Vec<DebridProvider> {
    DebridProvider::all()
        .into_iter()
        .filter(|p| exists(*p))
        .collect()
}

#[tauri::command]
#[specta::specta]
pub fn credentials_store(provider: DebridProvider, api_key: String) -> Result<(), CredentialError> {
    store(provider, &api_key)
}

#[tauri::command]
#[specta::specta]
pub fn credentials_get(provider: DebridProvider) -> Result<String, CredentialError> {
    get(provider)
}

#[tauri::command]
#[specta::specta]
pub fn credentials_exists(provider: DebridProvider) -> Result<bool, CredentialError> {
    Ok(exists(provider))
}

#[tauri::command]
#[specta::specta]
pub fn credentials_remove(provider: DebridProvider) -> Result<(), CredentialError> {
    remove(provider)
}

#[tauri::command]
#[specta::specta]
pub fn credentials_status(provider: DebridProvider) -> Result<CredentialStatus, CredentialError> {
    Ok(CredentialStatus {
        provider,
        has_credential: exists(provider),
    })
}

#[tauri::command]
#[specta::specta]
pub fn credentials_list() -> Result<CredentialInfo, CredentialError> {
    Ok(CredentialInfo {
        configured_providers: list_configured(),
    })
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    /// Run where no secret service is reachable (CI/sandbox): store must
    /// fall back to the private file instead of failing.
    #[test]
    fn falls_back_to_file_without_keyring() {
        let dir = std::env::temp_dir().join(format!("fl-cred-{}", std::process::id()));
        // SAFETY: single test touching these vars
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::remove_var("DBUS_SESSION_BUS_ADDRESS");
        }
        let p = DebridProvider::Deepbrid;
        store(p, "secret-key-123").expect("store should not fail");
        assert_eq!(get(p).unwrap(), "secret-key-123");
        assert!(list_configured().contains(&p));
        remove(p).unwrap();
        assert!(matches!(get(p), Err(CredentialError::NotFound)));

        let file = dir.join("fit-launcher/credentials.json");
        if file.exists() {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
