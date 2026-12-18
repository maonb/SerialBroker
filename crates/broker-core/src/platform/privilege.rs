//! Strict allowlisted privilege escalation for serial port access on Unix.
//!
//! Security invariants:
//! - Never executes a shell (`/bin/sh`, `bash`, etc.).
//! - Strictly validates device paths and usernames before constructing `argv`.
//! - Uses absolute binary paths (`/usr/bin/setfacl`, `/usr/sbin/usermod`, etc.).
//! - Passes passwords exclusively over `sudo -S -k -p "" --` stdin and overwrites
//!   the password buffer in memory before drop.
//! - Never logs, prints, or persists passwords (`Debug` redacts to `***`).

use crate::protocol::BrokerError;
use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Allowlisted privileged actions supported by SerialBroker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegedAction {
    /// Grant temporary R/W ACL for the current user on a single serial device.
    GrantTempAcl { device: PathBuf },
    /// Add the current user to a serial access group (`dialout` or `uucp`).
    AddUserToGroup { group: String },
    /// Install a udev rule file into `/etc/udev/rules.d/`.
    InstallUdevRule { rule_src: PathBuf },
}

/// Password wrapper that zeroes its bytes on drop and redacts `Debug`.
pub struct SecretPassword(Vec<u8>);

impl SecretPassword {
    pub fn new(password: String) -> Self {
        Self(password.into_bytes())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretPassword(***)")
    }
}

impl Drop for SecretPassword {
    fn drop(&mut self) {
        for b in &mut self.0 {
            // Volatile write prevents the compiler from eliding zeroing.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        self.0.clear();
    }
}

/// How to execute a `PrivilegedAction`.
#[derive(Debug)]
pub enum Escalator {
    /// Pipe password to `sudo -S -k -p "" -- <argv>`.
    SudoStdin(SecretPassword),
    /// Invoke system Polkit dialog (`pkexec <argv>`).
    Pkexec,
}

/// Structured outcome of a privilege escalation attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivilegeOutcome {
    Success { stdout: String },
    WrongPassword,
    NotInSudoers,
    ToolMissing(String),
    Cancelled,
    Failed(String),
}

/// Validate that `device` is a safe serial device path under `/dev/`.
pub fn validate_device_path(device: &Path) -> Result<PathBuf, BrokerError> {
    let raw = device.to_string_lossy();
    if raw.contains('\0')
        || raw.contains('\n')
        || raw.contains('\r')
        || raw.contains("..")
        || raw.contains(';')
        || raw.contains(' ')
    {
        return Err(BrokerError::InvalidConfig(format!(
            "Unsafe characters in device path: {raw}"
        )));
    }

    let resolved = if device.exists() {
        std::fs::canonicalize(device).unwrap_or_else(|_| device.to_path_buf())
    } else {
        device.to_path_buf()
    };

    let s = resolved.to_string_lossy();
    let valid_prefix = s.starts_with("/dev/tty")
        || s.starts_with("/dev/cu.")
        || s.starts_with("/dev/serial/by-id/");
    let valid_chars = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'));

    if !valid_prefix || !valid_chars {
        return Err(BrokerError::InvalidConfig(format!(
            "Device path '{s}' is outside allowed /dev serial paths"
        )));
    }
    Ok(resolved)
}

/// Validate that a Unix username or group name contains only safe POSIX characters.
pub fn validate_posix_name(name: &str) -> Result<(), BrokerError> {
    if name.is_empty() || name.len() > 64 {
        return Err(BrokerError::InvalidConfig(
            "Invalid Unix user/group name length".to_string(),
        ));
    }
    let valid = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !valid {
        return Err(BrokerError::InvalidConfig(format!(
            "Unsafe characters in Unix name: {name}"
        )));
    }
    Ok(())
}

/// Build the strict, shell-free `argv` for a `PrivilegedAction`.
pub fn build_argv(action: &PrivilegedAction, user: &str) -> Result<Vec<OsString>, BrokerError> {
    validate_posix_name(user)?;
    match action {
        PrivilegedAction::GrantTempAcl { device } => {
            let safe_dev = validate_device_path(device)?;
            let bin = find_binary(&["/usr/bin/setfacl", "/bin/setfacl"])
                .unwrap_or_else(|| "/usr/bin/setfacl".to_string());
            Ok(vec![
                OsString::from(bin),
                OsString::from("-m"),
                OsString::from(format!("u:{user}:rw")),
                safe_dev.into_os_string(),
            ])
        }
        PrivilegedAction::AddUserToGroup { group } => {
            if group != "dialout" && group != "uucp" && group != "plugdev" {
                return Err(BrokerError::InvalidConfig(format!(
                    "Group '{group}' is not in the serial allowlist"
                )));
            }
            let bin = find_binary(&["/usr/sbin/usermod", "/sbin/usermod", "/usr/bin/usermod"])
                .unwrap_or_else(|| "/usr/sbin/usermod".to_string());
            Ok(vec![
                OsString::from(bin),
                OsString::from("-aG"),
                OsString::from(group),
                OsString::from(user),
            ])
        }
        PrivilegedAction::InstallUdevRule { rule_src } => {
            if !rule_src.exists() {
                return Err(BrokerError::InvalidConfig(format!(
                    "Rule file does not exist: {}",
                    rule_src.display()
                )));
            }
            let bin = find_binary(&["/usr/bin/install", "/bin/install"])
                .unwrap_or_else(|| "/usr/bin/install".to_string());
            Ok(vec![
                OsString::from(bin),
                OsString::from("-m"),
                OsString::from("0644"),
                rule_src.as_os_str().to_os_string(),
                OsString::from("/etc/udev/rules.d/99-serialbroker.rules"),
            ])
        }
    }
}

/// Return a human-readable copy-pastable shell command for manual execution.
pub fn manual_command_preview(
    action: &PrivilegedAction,
    user: &str,
) -> Result<String, BrokerError> {
    let argv = build_argv(action, user)?;
    let joined = argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!("sudo {joined}"))
}

/// Execute an allowlisted `PrivilegedAction` using the chosen `Escalator`.
pub fn run_privileged(
    action: &PrivilegedAction,
    user: &str,
    escalator: Escalator,
) -> Result<PrivilegeOutcome, BrokerError> {
    let argv = build_argv(action, user)?;
    if argv.is_empty() {
        return Err(BrokerError::InvalidConfig("Empty argv".to_string()));
    }
    let tool = argv[0].to_string_lossy().into_owned();
    if !Path::new(&tool).exists() {
        return Ok(PrivilegeOutcome::ToolMissing(tool));
    }

    match escalator {
        Escalator::SudoStdin(password) => {
            let mut cmd = Command::new("sudo");
            cmd.arg("-S").arg("-k").arg("-p").arg("").arg("--");
            cmd.args(&argv);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return Ok(PrivilegeOutcome::ToolMissing(format!("sudo: {e}"))),
            };

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(password.as_bytes());
                let _ = stdin.write_all(b"\n");
                let _ = stdin.flush();
            }
            drop(password);

            let output = child.wait_with_output().map_err(BrokerError::Io)?;
            if output.status.success() {
                Ok(PrivilegeOutcome::Success {
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                })
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr).to_lowercase();
                if stderr.contains("incorrect password")
                    || stderr.contains("sorry, try again")
                    || stderr.contains("authentication failure")
                {
                    Ok(PrivilegeOutcome::WrongPassword)
                } else if stderr.contains("not in the sudoers") {
                    Ok(PrivilegeOutcome::NotInSudoers)
                } else {
                    Ok(PrivilegeOutcome::Failed(
                        String::from_utf8_lossy(&output.stderr).trim().to_string(),
                    ))
                }
            }
        }
        Escalator::Pkexec => {
            let mut cmd = Command::new("pkexec");
            cmd.args(&argv);
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            let output = match cmd.output() {
                Ok(o) => o,
                Err(e) => return Ok(PrivilegeOutcome::ToolMissing(format!("pkexec: {e}"))),
            };
            if output.status.success() {
                Ok(PrivilegeOutcome::Success {
                    stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                })
            } else if output.status.code() == Some(126) || output.status.code() == Some(127) {
                Ok(PrivilegeOutcome::Cancelled)
            } else {
                Ok(PrivilegeOutcome::Failed(
                    String::from_utf8_lossy(&output.stderr).trim().to_string(),
                ))
            }
        }
    }
}

/// Check if the current process has R/W access to a serial device path.
pub fn has_rw_access(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        let Ok(cstr) = CString::new(path.to_string_lossy().as_bytes()) else {
            return false;
        };
        unsafe { libc::access(cstr.as_ptr(), libc::R_OK | libc::W_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        true
    }
}

/// Return the current OS username.
pub fn current_username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string())
}

fn find_binary(candidates: &[&str]) -> Option<String> {
    for &c in candidates {
        if Path::new(c).exists() {
            return Some(c.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_password_redacts_debug() {
        let secret = SecretPassword::new("SuperSecret123!".to_string());
        let dbg = format!("{secret:?}");
        assert!(!dbg.contains("SuperSecret123!"));
        assert_eq!(dbg, "SecretPassword(***)");
    }

    #[test]
    fn rejects_shell_injection_in_device_path() {
        let bad_paths = [
            "/dev/ttyUSB0; rm -rf /",
            "/dev/ttyUSB0 && id",
            "/dev/../etc/passwd",
            "/etc/shadow",
            "/dev/ttyUSB0\nwhoami",
        ];
        for bad in bad_paths {
            assert!(
                validate_device_path(Path::new(bad)).is_err(),
                "expected rejection for {bad}"
            );
        }
    }

    #[test]
    fn allows_valid_dev_tty_and_builds_safe_argv() {
        let argv = build_argv(
            &PrivilegedAction::GrantTempAcl {
                device: PathBuf::from("/dev/ttyUSB0"),
            },
            "maonb",
        )
        .expect("valid ttyUSB0 should pass");
        assert!(argv[0].to_string_lossy().ends_with("setfacl"));
        assert_eq!(argv[1], "-m");
        assert_eq!(argv[2], "u:maonb:rw");
        assert_eq!(argv[3], "/dev/ttyUSB0");
    }

    #[test]
    fn rejects_non_allowlisted_group() {
        let res = build_argv(
            &PrivilegedAction::AddUserToGroup {
                group: "wheel".to_string(),
            },
            "maonb",
        );
        assert!(res.is_err());
    }
}
