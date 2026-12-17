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

/// Check whether the current Unix user belongs to `dialout` or `uucp` (or is root).
pub(crate) fn check_serial_permissions() -> (bool, String) {
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        return (true, "Running as root (euid=0)".to_string());
    }

    let egid = unsafe { libc::getegid() };
    let mut gids: Vec<libc::gid_t> = vec![egid];
    let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if n > 0 {
        let mut extra = vec![0 as libc::gid_t; n as usize];
        let count = unsafe { libc::getgroups(n, extra.as_mut_ptr()) };
        if count > 0 {
            gids.extend_from_slice(&extra[..count as usize]);
        }
    }

    let Ok(group_file) = std::fs::read_to_string("/etc/group") else {
        return (
            true,
            "Serial group check unavailable (/etc/group not readable)".to_string(),
        );
    };

    let mut serial_groups: Vec<(String, libc::gid_t)> = Vec::new();
    for line in group_file.lines() {
        let mut parts = line.split(':');
        let Some(name) = parts.next() else {
            continue;
        };
        let _pw = parts.next();
        let Some(gid_str) = parts.next() else {
            continue;
        };
        if matches!(name, "dialout" | "uucp") {
            if let Ok(gid) = gid_str.parse::<libc::gid_t>() {
                serial_groups.push((name.to_string(), gid));
            }
        }
    }

    if serial_groups.is_empty() {
        return (
            true,
            "No dialout/uucp group required on this Unix host".to_string(),
        );
    }

    for (name, gid) in &serial_groups {
        if gids.contains(gid) {
            return (
                true,
                format!("User is a member of serial group '{name}' (gid={gid})"),
            );
        }
    }

    let group_names: Vec<&str> = serial_groups.iter().map(|(n, _)| n.as_str()).collect();
    (
        false,
        format!(
            "User is not in serial group(s): {}; run `sudo usermod -aG {} $USER` and re-login",
            group_names.join(", "),
            group_names[0]
        ),
    )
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
