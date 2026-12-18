// crates/broker-core/src/platform/mod.rs

pub mod privilege;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocol::BrokerError;

// Re-exports from platform-specific module
pub fn default_cache_dir() -> PathBuf {
    os::default_cache_dir()
}

pub fn is_process_alive(pid: u32) -> bool {
    os::is_process_alive(pid)
}

/// Check OS-specific serial device permissions (e.g., `dialout`/`uucp` group on Linux).
pub fn check_serial_permissions() -> (bool, String) {
    os::check_serial_permissions()
}

/// Metadata persisted in the session lockfile for crash recovery.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LockMetadata {
    pub pid: u32,
    pub port_name: String,
    pub created_unix_secs: u64,
    pub resources: Vec<String>,
}

/// RAII guard that manages session lifecycle: lockfile creation, resource tracking,
/// termios snapshots, and cleanup on drop.
pub struct SessionGuard {
    lock_path: PathBuf,
    metadata: LockMetadata,
    resources: Vec<PathBuf>,
    termios: Vec<os::TermiosSnapshot>,
    recovered_stale: bool,
}

/// Compute a deterministic, per-port lockfile path inside `cache_dir`.
///
/// Canonicalizes `port_name` when it exists on disk so that a symlink (e.g.
/// `/dev/serial/by-id/...`) and its target (`/dev/ttyUSB0`) map to the same lockfile,
/// while distinct physical UART ports (`/dev/ttyUSB0` vs `/dev/ttyACM0`) never block each other.
pub fn lock_path_for_port_in(cache_dir: &Path, port_name: &str) -> PathBuf {
    let trimmed = port_name.trim();
    let canonical = fs::canonicalize(trimmed)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_string());
    let safe_key: String = canonical
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir.join(format!("session-{safe_key}.lock"))
}

/// Return the PID of an active SerialBroker process holding a lock on `port_name`, if any.
pub fn active_lock_holder_pid(port_name: &str) -> Option<u32> {
    if port_name.trim().is_empty() {
        return None;
    }
    let lock_path = lock_path_for_port_in(&default_cache_dir(), port_name);
    let content = fs::read_to_string(lock_path).ok()?;
    let meta: LockMetadata = serde_json::from_str(&content).ok()?;
    if meta.pid != 0 && is_process_alive(meta.pid) {
        Some(meta.pid)
    } else {
        None
    }
}

impl SessionGuard {
    /// Acquire a per-port session lock using the default cache directory.
    pub fn acquire(port_name: &str) -> Result<Self, BrokerError> {
        if port_name.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "port_name cannot be empty".to_string(),
            ));
        }
        let lock_path = lock_path_for_port_in(&default_cache_dir(), port_name);
        Self::acquire_at(lock_path, port_name)
    }

    /// Acquire a session lock at a specific path.
    pub fn acquire_at(lock_path: PathBuf, port_name: &str) -> Result<Self, BrokerError> {
        if port_name.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "port_name cannot be empty".to_string(),
            ));
        }

        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut recovered_stale = false;

        if lock_path.exists() {
            let content = fs::read_to_string(&lock_path)?;
            let meta: LockMetadata = match serde_json::from_str(&content) {
                Ok(m) => m,
                Err(_) => {
                    // Corrupt JSON: treat as stale and clean up
                    if let Err(e) = fs::remove_file(&lock_path) {
                        if e.kind() != io::ErrorKind::NotFound {
                            return Err(BrokerError::Io(e));
                        }
                    }
                    // Fall through to create new lock
                    LockMetadata {
                        pid: 0,
                        port_name: String::new(),
                        created_unix_secs: 0,
                        resources: vec![],
                    }
                }
            };

            if meta.pid != 0 && is_process_alive(meta.pid) {
                return Err(BrokerError::Transport(format!(
                    "active session already holds lock {} (pid {})",
                    lock_path.display(),
                    meta.pid
                )));
            }

            // Stale lock: clean up resources and lockfile
            for resource_path in &meta.resources {
                let _ = fs::remove_file(resource_path);
            }
            if let Err(e) = fs::remove_file(&lock_path) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(BrokerError::Io(e));
                }
            }
            recovered_stale = true;
        }

        // Create lockfile atomically
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    BrokerError::Transport(format!(
                        "lockfile {} was created by another process",
                        lock_path.display()
                    ))
                } else {
                    BrokerError::Io(e)
                }
            })?;

        let created_unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let metadata = LockMetadata {
            pid: std::process::id(),
            port_name: port_name.to_string(),
            created_unix_secs,
            resources: vec![],
        };

        let json = serde_json::to_string(&metadata).map_err(|e| {
            BrokerError::Transport(format!("failed to serialize lock metadata: {}", e))
        })?;

        use std::io::Write;
        let mut file_handle = file;
        file_handle
            .write_all(json.as_bytes())
            .map_err(BrokerError::Io)?;
        file_handle.flush().map_err(BrokerError::Io)?;

        drop(file_handle);

        Ok(Self {
            lock_path,
            metadata,
            resources: vec![],
            termios: vec![],
            recovered_stale,
        })
    }

    /// Returns true if this session recovered from a stale lockfile.
    pub fn recovered_stale_session(&self) -> bool {
        self.recovered_stale
    }

    /// Returns the path to the lockfile.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Register a resource path for cleanup on drop.
    pub fn register_resource(&mut self, path: PathBuf) -> Result<(), BrokerError> {
        self.resources.push(path.clone());
        self.metadata
            .resources
            .push(path.to_string_lossy().to_string());

        // Persist updated metadata atomically via temp file + rename
        let temp_path = self.lock_path.with_extension("lock.tmp");
        let json = serde_json::to_string(&self.metadata).map_err(|e| {
            BrokerError::Transport(format!("failed to serialize lock metadata: {}", e))
        })?;

        fs::write(&temp_path, json.as_bytes())?;
        fs::rename(&temp_path, &self.lock_path)?;

        Ok(())
    }

    /// Capture termios state for a file descriptor.
    pub fn attach_termios_fd(&mut self, fd: i32) -> Result<(), BrokerError> {
        let snapshot = os::TermiosSnapshot::capture(fd)?;
        self.termios.push(snapshot);
        Ok(())
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        // Restore termios in reverse order
        for snapshot in self.termios.iter().rev() {
            snapshot.restore();
        }

        // Remove all registered resources
        for resource in &self.resources {
            let _ = fs::remove_file(resource);
        }

        // Remove lockfile
        let _ = fs::remove_file(&self.lock_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    fn temp_test_path(name: &str) -> PathBuf {
        env::temp_dir().join(format!("serialbroker_test_{}_{}", name, std::process::id()))
    }

    #[test]
    fn normal_acquire_and_drop_removes_lockfile_and_resources() {
        let lock_path = temp_test_path("normal.lock");
        let resource_path = temp_test_path("resource.txt");

        // Create a dummy resource file
        fs::write(&resource_path, b"test").expect("write test resource");

        {
            let mut guard = SessionGuard::acquire_at(lock_path.clone(), "/dev/ttyUSB0")
                .expect("acquire session");
            assert!(!guard.recovered_stale_session());
            assert_eq!(guard.lock_path(), &lock_path);

            guard
                .register_resource(resource_path.clone())
                .expect("register resource");
        }

        // After drop, lockfile and resource should be gone
        assert!(!lock_path.exists(), "lockfile should be removed");
        assert!(!resource_path.exists(), "resource should be removed");
    }

    #[test]
    fn active_pid_in_existing_lockfile_rejects_second_acquire() {
        let lock_path = temp_test_path("active.lock");

        // Create a lockfile with current PID (which is alive)
        let meta = LockMetadata {
            pid: std::process::id(),
            port_name: "/dev/ttyUSB0".to_string(),
            created_unix_secs: 1234567890,
            resources: vec![],
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        fs::write(&lock_path, json).expect("write lockfile");

        // Second acquire should fail
        let result = SessionGuard::acquire_at(lock_path.clone(), "/dev/ttyUSB0");
        assert!(result.is_err());
        match result {
            Err(BrokerError::Transport(msg)) => {
                assert!(msg.contains("active session already holds lock"));
            }
            _ => panic!("expected Transport error"),
        }

        // Cleanup
        let _ = fs::remove_file(&lock_path);
    }

    #[test]
    fn dead_pid_triggers_stale_recovery_and_deletes_orphan_resources() {
        let lock_path = temp_test_path("stale.lock");
        let orphan_resource = temp_test_path("orphan.txt");

        // Create an orphan resource file
        fs::write(&orphan_resource, b"orphan").expect("write orphan");

        // Create a lockfile with a dead PID (u32::MAX / 2 is unlikely to be alive)
        let dead_pid = u32::MAX / 2;
        let meta = LockMetadata {
            pid: dead_pid,
            port_name: "/dev/ttyUSB0".to_string(),
            created_unix_secs: 1234567890,
            resources: vec![orphan_resource.to_string_lossy().to_string()],
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        fs::write(&lock_path, json).expect("write lockfile");

        // Acquire should succeed and recover from stale lock
        let guard = SessionGuard::acquire_at(lock_path.clone(), "/dev/ttyUSB0")
            .expect("acquire after stale recovery");

        assert!(guard.recovered_stale_session());
        assert!(
            !orphan_resource.exists(),
            "orphan resource should be deleted"
        );

        // Cleanup
        drop(guard);
        let _ = fs::remove_file(&lock_path);
    }

    #[test]
    fn corrupt_lockfile_is_treated_as_stale() {
        let lock_path = temp_test_path("corrupt.lock");

        // Write invalid JSON
        fs::write(&lock_path, b"not valid json {{{").expect("write corrupt lockfile");

        // Acquire should succeed
        let guard = SessionGuard::acquire_at(lock_path.clone(), "/dev/ttyUSB0")
            .expect("acquire after corrupt lockfile");

        assert!(guard.recovered_stale_session());

        // Cleanup
        drop(guard);
        let _ = fs::remove_file(&lock_path);
    }

    #[test]
    fn empty_port_name_is_rejected() {
        let lock_path = temp_test_path("empty_port.lock");
        let result = SessionGuard::acquire_at(lock_path, "");
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));
    }

    #[test]
    fn register_resource_persists_to_lockfile() {
        let lock_path = temp_test_path("persist.lock");
        let resource_path = temp_test_path("persist_resource.txt");

        fs::write(&resource_path, b"test").expect("write resource");

        {
            let mut guard =
                SessionGuard::acquire_at(lock_path.clone(), "/dev/ttyUSB0").expect("acquire");
            guard
                .register_resource(resource_path.clone())
                .expect("register");

            // Read lockfile and verify resource is listed
            let content = fs::read_to_string(&lock_path).expect("read lockfile");
            let meta: LockMetadata = serde_json::from_str(&content).expect("parse");
            assert_eq!(meta.resources.len(), 1);
            assert_eq!(
                meta.resources[0],
                resource_path.to_string_lossy().to_string()
            );
        }

        // Cleanup
        let _ = fs::remove_file(&resource_path);
    }

    #[test]
    fn distinct_ports_acquire_independent_locks_simultaneously() {
        let dir = temp_test_path("per-port-locks");
        let lock_usb0 = lock_path_for_port_in(&dir, "/dev/ttyUSB0");
        let lock_acm0 = lock_path_for_port_in(&dir, "/dev/ttyACM0");
        assert_ne!(lock_usb0, lock_acm0);

        let _g1 = SessionGuard::acquire_at(lock_usb0.clone(), "/dev/ttyUSB0")
            .expect("first port lock should succeed");
        let _g2 = SessionGuard::acquire_at(lock_acm0.clone(), "/dev/ttyACM0")
            .expect("second distinct port lock should succeed simultaneously");

        // Same port must still be blocked
        let dup = SessionGuard::acquire_at(lock_usb0, "/dev/ttyUSB0");
        assert!(dup.is_err(), "duplicate lock on same port must fail");

        let _ = fs::remove_dir_all(&dir);
    }
}
