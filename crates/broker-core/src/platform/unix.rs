//! Unix-specific lifecycle helpers (isolated inside `platform/`).

use std::mem::MaybeUninit;
use std::path::PathBuf;

use crate::protocol::BrokerError;

/// Best-effort process liveness check on Unix using `kill(pid, 0)`.
pub(crate) fn is_process_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    // EPERM means the process exists but we lack permission to signal it.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Captures and restores terminal attributes for a file descriptor.
#[derive(Debug, Clone)]
pub(crate) struct TermiosSnapshot {
    fd: i32,
    saved: libc::termios,
}

impl TermiosSnapshot {
    /// Capture the current terminal attributes of `fd`.
    pub(crate) fn capture(fd: i32) -> Result<Self, BrokerError> {
        let mut termios = MaybeUninit::<libc::termios>::zeroed();
        let rc = unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) };
        if rc < 0 {
            return Err(BrokerError::Io(std::io::Error::last_os_error()));
        }
        Ok(Self {
            fd,
            saved: unsafe { termios.assume_init() },
        })
    }

    /// Restore previously captured terminal attributes (best-effort).
    pub(crate) fn restore(&self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
        }
    }
}

impl Drop for TermiosSnapshot {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Default per-user cache directory for ephemeral session lockfiles on Unix.
pub(crate) fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("serialbroker");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".cache").join("serialbroker");
        }
    }
    std::env::temp_dir().join("serialbroker")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_is_alive() {
        assert!(is_process_alive(std::process::id()));
    }

    #[test]
    fn pid_zero_is_not_alive() {
        assert!(!is_process_alive(0));
    }

    #[test]
    fn capture_invalid_fd_returns_io_error() {
        let result = TermiosSnapshot::capture(-1);
        assert!(result.is_err());
        match result {
            Err(BrokerError::Io(_)) => {} // expected
            other => panic!("expected BrokerError::Io, got {:?}", other),
        }
    }
}
