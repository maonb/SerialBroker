//! Windows-specific lifecycle helpers (isolated inside `platform/`).

use std::path::PathBuf;

use crate::protocol::BrokerError;

/// Best-effort process liveness check on Windows without heavy Win32 crate dependencies.
pub(crate) fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    pid == std::process::id()
}

/// No-op terminal attribute snapshot on Windows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TermiosSnapshot;

impl TermiosSnapshot {
    pub(crate) fn capture(_fd: i32) -> Result<Self, BrokerError> {
        Ok(Self)
    }

    pub(crate) fn restore(&self) {}
}

/// Default per-user cache directory for ephemeral session lockfiles on Windows.
pub(crate) fn default_cache_dir() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        if !local_app_data.is_empty() {
            return PathBuf::from(local_app_data).join("serialbroker");
        }
    }
    std::env::temp_dir().join("serialbroker")
}

/// Check serial port permissions on Windows.
pub(crate) fn check_serial_permissions() -> (bool, String) {
    (
        true,
        "Windows COM port access uses standard user ACLs".to_string(),
    )
}
