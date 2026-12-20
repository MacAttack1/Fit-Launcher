//! Non-Windows stand-in for the installer controller.
//!
//! The real controller drives Windows setup.exe installers through a named-pipe
//! service, which doesn't exist on Linux/SteamOS. This keeps the same API so the
//! rest of the app compiles; every call is a no-op and nothing is ever queued.

use specta::Type;
use uuid::Uuid;

#[derive(serde::Serialize, Type)]
pub struct QueueStatus {
    pub queue: Vec<String>,
    pub active: Option<String>,
}

pub struct ControllerManager;

static MANAGER: ControllerManager = ControllerManager;

impl ControllerManager {
    pub fn global() -> &'static ControllerManager {
        &MANAGER
    }

    pub fn ensure_running(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn register_download(&self, _job_id: Uuid) -> Result<(), String> {
        Ok(())
    }

    pub fn cancel_download(&self, _job_id: Uuid) -> Result<(), String> {
        Ok(())
    }

    pub fn shutdown_if_idle(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        false
    }
}

pub fn get_install_queue_status() -> Result<QueueStatus, String> {
    Ok(QueueStatus {
        queue: Vec::new(),
        active: None,
    })
}
