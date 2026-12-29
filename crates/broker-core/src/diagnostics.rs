// crates/broker-core/src/diagnostics.rs

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::platform::{
    check_serial_permissions, default_cache_dir, is_process_alive, LockMetadata,
};
use crate::protocol::{BrokerError, CONTRACT_VERSION};
use crate::transport::scanner::{scan_os_ports, ScannedPort};

// ---------------------------------------------------------------------------
// DiagnosticSeverity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiagnosticSeverity {
    Ok,
    Info,
    Warn,
    Error,
}

// ---------------------------------------------------------------------------
// DiagnosticCheck
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub severity: DiagnosticSeverity,
    pub detail: String,
    pub remediation: Option<String>,
}

// ---------------------------------------------------------------------------
// DiagnosticReport
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticReport {
    pub contract_version: String,
    pub os: String,
    pub arch: String,
    pub generated_unix_secs: u64,
    pub checks: Vec<DiagnosticCheck>,
    pub discovered_ports: Vec<ScannedPort>,
}

// ---------------------------------------------------------------------------
// DiagnosticBundle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticBundle {
    pub report: DiagnosticReport,
    pub recent_logs: Vec<String>,
}

// ---------------------------------------------------------------------------
// run_diagnostics
// ---------------------------------------------------------------------------

pub fn run_diagnostics() -> DiagnosticReport {
    let mut checks: Vec<DiagnosticCheck> = Vec::new();

    // 1. contract_version check
    checks.push(DiagnosticCheck {
        name: "contract_version".to_string(),
        severity: DiagnosticSeverity::Ok,
        detail: format!("Contract version: {CONTRACT_VERSION}"),
        remediation: None,
    });

    // 2. cache_dir writability check
    checks.push(check_cache_dir_writable());

    // 3. session_lock check
    checks.push(check_session_lock());

    // 4. serial_permissions check
    checks.push(check_serial_perms());

    // 5. port_scan check
    let discovered_ports = match scan_os_ports() {
        Ok(ports) => {
            let count = ports.len();
            let severity = if count == 0 {
                DiagnosticSeverity::Info
            } else {
                DiagnosticSeverity::Ok
            };
            checks.push(DiagnosticCheck {
                name: "port_scan".to_string(),
                severity,
                detail: format!("Discovered {count} serial port(s)"),
                remediation: None,
            });
            ports
        }
        Err(e) => {
            checks.push(DiagnosticCheck {
                name: "port_scan".to_string(),
                severity: DiagnosticSeverity::Warn,
                detail: format!("Port scan failed: {e}"),
                remediation: Some(
                    "Ensure serial subsystem is accessible and drivers are loaded".to_string(),
                ),
            });
            Vec::new()
        }
    };

    let generated_unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    DiagnosticReport {
        contract_version: CONTRACT_VERSION.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        generated_unix_secs,
        checks,
        discovered_ports,
    }
}

// ---------------------------------------------------------------------------
// Internal check helpers
// ---------------------------------------------------------------------------

fn check_cache_dir_writable() -> DiagnosticCheck {
    let cache_dir = default_cache_dir();

    // Attempt to create the directory if it doesn't exist.
    if let Err(e) = fs::create_dir_all(&cache_dir) {
        return DiagnosticCheck {
            name: "cache_dir".to_string(),
            severity: DiagnosticSeverity::Error,
            detail: format!("Cannot create cache directory {}: {e}", cache_dir.display()),
            remediation: Some(format!(
                "Create the directory manually or adjust permissions on {}",
                cache_dir.display()
            )),
        };
    }

    // Write a temporary probe file and then delete it.
    let probe_path = cache_dir.join(".serialbroker_diag_probe");
    match fs::write(&probe_path, b"probe") {
        Ok(()) => match fs::remove_file(&probe_path) {
            Ok(()) => DiagnosticCheck {
                name: "cache_dir".to_string(),
                severity: DiagnosticSeverity::Ok,
                detail: format!("Cache directory {} is writable", cache_dir.display()),
                remediation: None,
            },
            Err(e) => DiagnosticCheck {
                name: "cache_dir".to_string(),
                severity: DiagnosticSeverity::Warn,
                detail: format!(
                    "Cache directory {} is writable but probe cleanup failed: {e}",
                    cache_dir.display()
                ),
                remediation: None,
            },
        },
        Err(e) => DiagnosticCheck {
            name: "cache_dir".to_string(),
            severity: DiagnosticSeverity::Error,
            detail: format!(
                "Cache directory {} is not writable: {e}",
                cache_dir.display()
            ),
            remediation: Some(format!("Fix permissions on {}", cache_dir.display())),
        },
    }
}

fn check_session_lock() -> DiagnosticCheck {
    let cache_dir = default_cache_dir();
    let entries = match fs::read_dir(&cache_dir) {
        Ok(rd) => rd,
        Err(_) => {
            return DiagnosticCheck {
                name: "session_lock".to_string(),
                severity: DiagnosticSeverity::Ok,
                detail: "No active session lock found".to_string(),
                remediation: None,
            };
        }
    };

    let mut active_locks: Vec<String> = Vec::new();
    let mut stale_locks: Vec<String> = Vec::new();
    let mut corrupt_locks: Vec<String> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !fname.starts_with("session") || !fname.ends_with(".lock") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            corrupt_locks.push(fname.to_string());
            continue;
        };
        let Ok(meta) = serde_json::from_str::<LockMetadata>(&content) else {
            corrupt_locks.push(fname.to_string());
            continue;
        };
        if meta.pid != 0 && is_process_alive(meta.pid) {
            active_locks.push(format!("pid {} ({})", meta.pid, meta.port_name));
        } else {
            stale_locks.push(format!("pid {} ({})", meta.pid, meta.port_name));
        }
    }

    if !stale_locks.is_empty() || !corrupt_locks.is_empty() {
        let mut parts = Vec::new();
        if !stale_locks.is_empty() {
            parts.push(format!("stale: {}", stale_locks.join(", ")));
        }
        if !corrupt_locks.is_empty() {
            parts.push(format!("corrupt: {}", corrupt_locks.join(", ")));
        }
        if !active_locks.is_empty() {
            parts.push(format!("active: {}", active_locks.join(", ")));
        }
        DiagnosticCheck {
            name: "session_lock".to_string(),
            severity: DiagnosticSeverity::Warn,
            detail: format!("Session lock issue(s): {}", parts.join("; ")),
            remediation: Some(
                "Stale locks are auto-recovered on next launch, or remove them from the cache dir"
                    .to_string(),
            ),
        }
    } else if !active_locks.is_empty() {
        DiagnosticCheck {
            name: "session_lock".to_string(),
            severity: DiagnosticSeverity::Info,
            detail: format!("Active session lock(s): {}", active_locks.join(", ")),
            remediation: None,
        }
    } else {
        DiagnosticCheck {
            name: "session_lock".to_string(),
            severity: DiagnosticSeverity::Ok,
            detail: "No active session lock found".to_string(),
            remediation: None,
        }
    }
}

fn check_serial_perms() -> DiagnosticCheck {
    let (ok, detail) = check_serial_permissions();
    if ok {
        DiagnosticCheck {
            name: "serial_permissions".to_string(),
            severity: DiagnosticSeverity::Ok,
            detail,
            remediation: None,
        }
    } else {
        DiagnosticCheck {
            name: "serial_permissions".to_string(),
            severity: DiagnosticSeverity::Warn,
            detail,
            remediation: Some(
                "Add your user to the appropriate serial group (e.g., dialout or uucp) \
                 and re-login"
                    .to_string(),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// redact_sensitive_line
// ---------------------------------------------------------------------------

pub fn redact_sensitive_line(line: &str) -> String {
    let mut result = line.to_string();

    // Redact `AUTH <token>` (case-insensitive prefix "AUTH " followed by a token).
    // We do a case-insensitive scan for "AUTH " at any position.
    result = redact_auth_tokens(&result);

    // Redact `token=<val>` -> `token=[REDACTED]`
    result = redact_token_equals(&result);

    // Redact `token: <val>` -> `token: [REDACTED]`
    result = redact_token_colon(&result);

    result
}

/// Find all occurrences of "AUTH " (case-insensitive) followed by a non-whitespace
/// token and replace the token with `[REDACTED]`.
fn redact_auth_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut result = String::with_capacity(input.len());
    let mut i = 0;

    while i < len {
        // Check for "AUTH " case-insensitively (4 chars + space = 5 chars).
        if i + 5 <= len && bytes[i..i + 5].eq_ignore_ascii_case(b"AUTH ") {
            result.push_str("AUTH ");
            i += 5;
            // Skip any additional whitespace between "AUTH " and the token.
            // Actually, the spec says "AUTH <token>", so the token starts right after the space.
            // Consume non-whitespace characters as the token.
            if i < len && !bytes[i].is_ascii_whitespace() {
                // Skip the token value.
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                result.push_str("[REDACTED]");
            }
        } else {
            // Copy the next character (handle UTF-8 properly).
            let ch = input[i..].chars().next();
            match ch {
                Some(c) => {
                    result.push(c);
                    i += c.len_utf8();
                }
                None => break,
            }
        }
    }

    result
}

/// Redact `token=<val>` patterns to `token=[REDACTED]`.
fn redact_token_equals(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Look for "token=" (case-sensitive as per spec).
        if i + 6 <= len && &bytes[i..i + 6] == b"token=" {
            result.push_str("token=[REDACTED]");
            i += 6;
            // Skip the value (non-whitespace, non-delimiter characters).
            while i < len
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b','
                && bytes[i] != b';'
                && bytes[i] != b'"'
                && bytes[i] != b'\''
            {
                i += 1;
            }
        } else {
            let ch = input[i..].chars().next();
            match ch {
                Some(c) => {
                    result.push(c);
                    i += c.len_utf8();
                }
                None => break,
            }
        }
    }

    result
}

/// Redact `token: <val>` patterns to `token: [REDACTED]`.
fn redact_token_colon(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Look for "token:" (case-sensitive as per spec).
        if i + 6 <= len && &bytes[i..i + 6] == b"token:" {
            result.push_str("token:");
            i += 6;
            // Skip optional whitespace after colon.
            while i < len && bytes[i] == b' ' {
                result.push(' ');
                i += 1;
            }
            // Skip the value (non-whitespace, non-delimiter characters).
            if i < len && !bytes[i].is_ascii_whitespace() {
                result.push_str("[REDACTED]");
                while i < len
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b','
                    && bytes[i] != b';'
                    && bytes[i] != b'"'
                    && bytes[i] != b'\''
                {
                    i += 1;
                }
            }
        } else {
            let ch = input[i..].chars().next();
            match ch {
                Some(c) => {
                    result.push(c);
                    i += c.len_utf8();
                }
                None => break,
            }
        }
    }

    result
}

// ---------------------------------------------------------------------------
// export_diagnostic_bundle
// ---------------------------------------------------------------------------

pub fn export_diagnostic_bundle(
    output_path: &Path,
    recent_logs: &[String],
) -> Result<PathBuf, BrokerError> {
    // Create parent directory if needed.
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Cap recent_logs to the last 500 entries and redact each line.
    let capped_logs: Vec<String> = {
        let start = if recent_logs.len() > 500 {
            recent_logs.len() - 500
        } else {
            0
        };
        recent_logs[start..]
            .iter()
            .map(|line| redact_sensitive_line(line))
            .collect()
    };

    let report = run_diagnostics();

    let bundle = DiagnosticBundle {
        report,
        recent_logs: capped_logs,
    };

    let json = serde_json::to_string_pretty(&bundle).map_err(|e| {
        BrokerError::Transport(format!("Failed to serialize diagnostic bundle: {e}"))
    })?;

    let mut file = fs::File::create(output_path)?;
    file.write_all(json.as_bytes())?;
    file.flush()?;

    Ok(output_path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- run_diagnostics -----------------------------------------------------

    #[test]
    fn run_diagnostics_produces_valid_report() {
        let report = run_diagnostics();

        // contract_version check should be present and Ok.
        let cv_check = report.checks.iter().find(|c| c.name == "contract_version");
        assert!(cv_check.is_some(), "contract_version check must be present");
        let cv = cv_check.unwrap();
        assert_eq!(cv.severity, DiagnosticSeverity::Ok);
        assert!(cv.detail.contains(CONTRACT_VERSION));

        // cache_dir check should be present.
        assert!(
            report.checks.iter().any(|c| c.name == "cache_dir"),
            "cache_dir check must be present"
        );

        // session_lock check should be present.
        assert!(
            report.checks.iter().any(|c| c.name == "session_lock"),
            "session_lock check must be present"
        );

        // serial_permissions check should be present.
        assert!(
            report.checks.iter().any(|c| c.name == "serial_permissions"),
            "serial_permissions check must be present"
        );

        // port_scan check should be present.
        assert!(
            report.checks.iter().any(|c| c.name == "port_scan"),
            "port_scan check must be present"
        );

        // OS and arch should be non-empty.
        assert!(!report.os.is_empty());
        assert!(!report.arch.is_empty());

        // generated_unix_secs should be reasonable (after 2020-01-01).
        assert!(report.generated_unix_secs > 1_577_836_800);

        // contract_version field should match.
        assert_eq!(report.contract_version, CONTRACT_VERSION);
    }

    // -- redact_sensitive_line -----------------------------------------------

    #[test]
    fn redact_auth_token_basic() {
        assert_eq!(redact_sensitive_line("AUTH secret123"), "AUTH [REDACTED]");
    }

    #[test]
    fn redact_auth_token_case_insensitive() {
        assert_eq!(redact_sensitive_line("auth mytoken"), "AUTH [REDACTED]");
        assert_eq!(redact_sensitive_line("Auth abc"), "AUTH [REDACTED]");
        assert_eq!(redact_sensitive_line("AUTH tok"), "AUTH [REDACTED]");
    }

    #[test]
    fn redact_auth_token_in_context() {
        assert_eq!(
            redact_sensitive_line("Connected AUTH supersecret to port"),
            "Connected AUTH [REDACTED] to port"
        );
    }

    #[test]
    fn redact_token_equals() {
        assert_eq!(redact_sensitive_line("token=abc123"), "token=[REDACTED]");
    }

    #[test]
    fn redact_token_equals_in_context() {
        assert_eq!(
            redact_sensitive_line("config: token=mysecret, other=1"),
            "config: token=[REDACTED], other=1"
        );
    }

    #[test]
    fn redact_token_colon() {
        assert_eq!(redact_sensitive_line("token: abc123"), "token: [REDACTED]");
    }

    #[test]
    fn redact_token_colon_in_context() {
        assert_eq!(
            redact_sensitive_line("header token: xyz; done"),
            "header token: [REDACTED]; done"
        );
    }

    #[test]
    fn redact_no_sensitive_data() {
        let line = "Normal log line with no secrets";
        assert_eq!(redact_sensitive_line(line), line);
    }

    #[test]
    fn redact_multiple_patterns_in_one_line() {
        let input = "AUTH tok1 token=val2 token: val3";
        let result = redact_sensitive_line(input);
        assert!(result.contains("AUTH [REDACTED]"));
        assert!(result.contains("token=[REDACTED]"));
        assert!(result.contains("token: [REDACTED]"));
        assert!(!result.contains("tok1"));
        assert!(!result.contains("val2"));
        assert!(!result.contains("val3"));
    }

    // -- export_diagnostic_bundle --------------------------------------------

    #[test]
    fn export_bundle_json_roundtrip() {
        let tmp_dir =
            std::env::temp_dir().join(format!("serialbroker_diag_test_{}", std::process::id()));
        let output_path = tmp_dir.join("bundle.json");

        // Clean up from previous runs.
        let _ = fs::remove_dir_all(&tmp_dir);

        let logs: Vec<String> = vec![
            "AUTH mytoken".to_string(),
            "token=secret".to_string(),
            "Normal line".to_string(),
        ];

        let result = export_diagnostic_bundle(&output_path, &logs);
        assert!(result.is_ok(), "export should succeed: {:?}", result.err());
        assert_eq!(result.unwrap(), output_path);

        // Read back and deserialize.
        let json = fs::read_to_string(&output_path).expect("read bundle file");
        let bundle: DiagnosticBundle = serde_json::from_str(&json).expect("deserialize bundle");

        // Verify report fields.
        assert_eq!(bundle.report.contract_version, CONTRACT_VERSION);
        assert!(!bundle.report.os.is_empty());
        assert!(!bundle.report.arch.is_empty());
        assert!(bundle.report.generated_unix_secs > 0);
        assert!(!bundle.report.checks.is_empty());

        // Verify logs are redacted.
        assert_eq!(bundle.recent_logs.len(), 3);
        assert_eq!(bundle.recent_logs[0], "AUTH [REDACTED]");
        assert_eq!(bundle.recent_logs[1], "token=[REDACTED]");
        assert_eq!(bundle.recent_logs[2], "Normal line");

        // Cleanup.
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_bundle_caps_at_500_lines() {
        let tmp_dir =
            std::env::temp_dir().join(format!("serialbroker_diag_cap_test_{}", std::process::id()));
        let output_path = tmp_dir.join("capped_bundle.json");

        let _ = fs::remove_dir_all(&tmp_dir);

        // Create 700 log lines.
        let logs: Vec<String> = (0..700).map(|i| format!("AUTH token{i}")).collect();

        let result = export_diagnostic_bundle(&output_path, &logs);
        assert!(result.is_ok());

        let json = fs::read_to_string(&output_path).expect("read bundle");
        let bundle: DiagnosticBundle = serde_json::from_str(&json).expect("deserialize");

        // Should be capped to 500 entries (the last 500).
        assert_eq!(bundle.recent_logs.len(), 500);

        // The first entry should be from index 200 (700 - 500 = 200).
        assert_eq!(bundle.recent_logs[0], "AUTH [REDACTED]");
        // The last entry should be from index 699.
        assert_eq!(bundle.recent_logs[499], "AUTH [REDACTED]");

        // Verify redaction happened on all entries.
        for line in &bundle.recent_logs {
            assert!(line.contains("[REDACTED]"));
            assert!(!line.contains("token2"));
        }

        // Cleanup.
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_bundle_redacts_in_logs() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "serialbroker_diag_redact_test_{}",
            std::process::id()
        ));
        let output_path = tmp_dir.join("redact_bundle.json");

        let _ = fs::remove_dir_all(&tmp_dir);

        let logs: Vec<String> = vec![
            "AUTH supersecret123".to_string(),
            "token=abc".to_string(),
            "token: xyz".to_string(),
            "safe line".to_string(),
        ];

        let result = export_diagnostic_bundle(&output_path, &logs);
        assert!(result.is_ok());

        let json = fs::read_to_string(&output_path).expect("read bundle");
        let bundle: DiagnosticBundle = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(bundle.recent_logs[0], "AUTH [REDACTED]");
        assert_eq!(bundle.recent_logs[1], "token=[REDACTED]");
        assert_eq!(bundle.recent_logs[2], "token: [REDACTED]");
        assert_eq!(bundle.recent_logs[3], "safe line");

        // Cleanup.
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn export_bundle_creates_parent_dirs() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "serialbroker_diag_mkdir_test_{}",
            std::process::id()
        ));
        let output_path = tmp_dir.join("nested").join("dir").join("bundle.json");

        let _ = fs::remove_dir_all(&tmp_dir);

        let result = export_diagnostic_bundle(&output_path, &[]);
        assert!(result.is_ok());
        assert!(output_path.exists());

        // Cleanup.
        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn diagnostic_severity_serde_roundtrip() {
        for severity in [
            DiagnosticSeverity::Ok,
            DiagnosticSeverity::Info,
            DiagnosticSeverity::Warn,
            DiagnosticSeverity::Error,
        ] {
            let json = serde_json::to_string(&severity).expect("serialize severity");
            let back: DiagnosticSeverity =
                serde_json::from_str(&json).expect("deserialize severity");
            assert_eq!(severity, back);
        }
    }

    #[test]
    fn diagnostic_check_serde_roundtrip() {
        let check = DiagnosticCheck {
            name: "test_check".to_string(),
            severity: DiagnosticSeverity::Warn,
            detail: "something happened".to_string(),
            remediation: Some("fix it".to_string()),
        };
        let json = serde_json::to_string(&check).expect("serialize check");
        let back: DiagnosticCheck = serde_json::from_str(&json).expect("deserialize check");
        assert_eq!(check, back);
    }
}
