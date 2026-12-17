//! Serial port scanner with USB adapter classification and stable-ID resolution.

use crate::protocol::BrokerError;

// ---------------------------------------------------------------------------
// ScannedPort
// ---------------------------------------------------------------------------

/// A serial port discovered during a system scan, enriched with adapter
/// classification and (on Linux) a stable by-id path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScannedPort {
    pub port_name: String,
    pub stable_id: Option<String>,
    pub description: String,
    pub adapter_hint: Option<String>,
}

// ---------------------------------------------------------------------------
// classify_usb_adapter
// ---------------------------------------------------------------------------

/// Classify a USB serial adapter by its vendor and product IDs.
///
/// Returns a human-readable adapter family name, or `None` if the
/// `(vid, pid)` pair is not recognised.
pub fn classify_usb_adapter(vid: u16, pid: u16) -> Option<&'static str> {
    match vid {
        0x0403 => Some("FTDI FT232"),
        0x10C4 => Some("Silicon Labs CP210x"),
        0x1A86 => Some("WCH CH340/CH341"),
        0x067B => Some("Prolific PL2303"),
        _ => {
            let _ = pid; // pid is accepted for future use but not inspected today
            None
        }
    }
}

// ---------------------------------------------------------------------------
// scan_os_ports
// ---------------------------------------------------------------------------

/// Enumerate all serial ports visible to the operating system, enriching
/// each entry with an adapter hint, a human-readable description, and (on
/// Linux) a stable by-id path when one can be resolved.
///
/// Results are sorted deterministically: ports with a `stable_id` appear
/// first, then all ports are ordered lexicographically by `port_name`.
pub fn scan_os_ports() -> Result<Vec<ScannedPort>, BrokerError> {
    let raw_ports = tokio_serial::available_ports().map_err(|e| match e.kind() {
        tokio_serial::ErrorKind::Io(std::io::ErrorKind::NotFound) => {
            BrokerError::PortNotFound(e.to_string())
        }
        _ => BrokerError::Io(std::io::Error::other(e.to_string())),
    })?;

    // Build a map from canonicalized port_name -> stable_id (Linux only).
    #[cfg(target_os = "linux")]
    let stable_map = build_linux_stable_map();

    let mut ports: Vec<ScannedPort> = raw_ports
        .into_iter()
        .map(|info| {
            let (description, adapter_hint) = describe_port(&info.port_type);

            #[cfg(target_os = "linux")]
            let stable_id = {
                let canonical = std::fs::canonicalize(&info.port_name)
                    .ok()
                    .and_then(|p| p.into_os_string().into_string().ok());
                match canonical {
                    Some(canon) => stable_map.get(&canon).cloned(),
                    None => None,
                }
            };

            #[cfg(not(target_os = "linux"))]
            let stable_id: Option<String> = None;

            ScannedPort {
                port_name: info.port_name,
                stable_id,
                description,
                adapter_hint,
            }
        })
        .collect();

    // macOS: prefer /dev/cu.* over /dev/tty.* when both exist for the same
    // logical device.
    #[cfg(target_os = "macos")]
    {
        ports = filter_macos_ports(ports);
    }

    // Windows: COMx ports are kept directly (no filtering needed).
    #[cfg(windows)]
    {
        // No additional filtering required.
    }

    // Deterministic sort: stable_id.is_some() first, then by port_name.
    ports.sort_by(|a, b| {
        b.stable_id
            .is_some()
            .cmp(&a.stable_id.is_some())
            .then_with(|| a.port_name.cmp(&b.port_name))
    });

    Ok(ports)
}

// ---------------------------------------------------------------------------
// Platform helpers
// ---------------------------------------------------------------------------

/// Build a map of `canonical_port_path -> stable_by_id_path` by scanning
/// `/dev/serial/by-id` on Linux.
#[cfg(target_os = "linux")]
fn build_linux_stable_map() -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();

    let by_id_dir = match std::fs::read_dir("/dev/serial/by-id") {
        Ok(rd) => rd,
        Err(_) => return map,
    };

    for entry in by_id_dir.flatten() {
        let entry_path = entry.path();
        let canonical_target = match std::fs::canonicalize(&entry_path) {
            Ok(p) => p,
            Err(_) => continue,
        };

        let target_str = match canonical_target.into_os_string().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };

        let stable_id_str = match entry_path.into_os_string().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };

        map.insert(target_str, stable_id_str);
    }

    map
}

/// On macOS, filter out `/dev/tty.*` entries when a corresponding `/dev/cu.*`
/// entry exists. The convention is that `cu.*` (call-out) devices are preferred
/// for initiating connections.
#[cfg(target_os = "macos")]
fn filter_macos_ports(ports: Vec<ScannedPort>) -> Vec<ScannedPort> {
    let cu_names: std::collections::HashSet<String> = ports
        .iter()
        .filter(|p| p.port_name.starts_with("/dev/cu."))
        .map(|p| p.port_name.clone())
        .collect();

    ports
        .into_iter()
        .filter(|p| {
            if p.port_name.starts_with("/dev/tty.") {
                // Derive the expected cu.* counterpart: /dev/tty.Foo -> /dev/cu.Foo
                let suffix = &p.port_name["/dev/tty.".len()..];
                let cu_candidate = format!("/dev/cu.{suffix}");
                !cu_names.contains(&cu_candidate)
            } else {
                true
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Port description helper
// ---------------------------------------------------------------------------

/// Produce a human-readable description and optional adapter hint from a
/// `tokio_serial::SerialPortType`.
fn describe_port(port_type: &tokio_serial::SerialPortType) -> (String, Option<String>) {
    match port_type {
        tokio_serial::SerialPortType::UsbPort(usb) => {
            let manufacturer = usb.manufacturer.as_deref().unwrap_or("Unknown");
            let product = usb.product.as_deref().unwrap_or("Unknown");
            let description = format!(
                "USB {manufacturer} {product} ({vid:04x}:{pid:04x})",
                vid = usb.vid,
                pid = usb.pid,
            );
            let adapter_hint = classify_usb_adapter(usb.vid, usb.pid).map(String::from);
            (description, adapter_hint)
        }
        tokio_serial::SerialPortType::BluetoothPort => ("Bluetooth".to_string(), None),
        tokio_serial::SerialPortType::PciPort => ("PCI".to_string(), None),
        tokio_serial::SerialPortType::Unknown => ("Unknown".to_string(), None),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- classify_usb_adapter ------------------------------------------------

    #[test]
    fn classify_ftdi() {
        assert_eq!(classify_usb_adapter(0x0403, 0x6001), Some("FTDI FT232"));
    }

    #[test]
    fn classify_cp210x() {
        assert_eq!(
            classify_usb_adapter(0x10C4, 0xEA60),
            Some("Silicon Labs CP210x")
        );
    }

    #[test]
    fn classify_ch340() {
        assert_eq!(
            classify_usb_adapter(0x1A86, 0x7523),
            Some("WCH CH340/CH341")
        );
    }

    #[test]
    fn classify_pl2303() {
        assert_eq!(
            classify_usb_adapter(0x067B, 0x2303),
            Some("Prolific PL2303")
        );
    }

    #[test]
    fn classify_unknown_returns_none() {
        assert_eq!(classify_usb_adapter(0xDEAD, 0xBEEF), None);
    }

    // -- ScannedPort serde round-trip ----------------------------------------

    #[test]
    fn scanned_port_serde_roundtrip() {
        let port = ScannedPort {
            port_name: "/dev/ttyUSB0".to_string(),
            stable_id: Some("/dev/serial/by-id/usb-FTDI_FT232R-if00-port0".to_string()),
            description: "USB FTDI FT232R (0403:6001)".to_string(),
            adapter_hint: Some("FTDI FT232".to_string()),
        };

        let json = serde_json::to_string(&port).expect("serialize ScannedPort");
        let back: ScannedPort = serde_json::from_str(&json).expect("deserialize ScannedPort");
        assert_eq!(port, back);
    }

    #[test]
    fn scanned_port_serde_roundtrip_no_optional_fields() {
        let port = ScannedPort {
            port_name: "COM3".to_string(),
            stable_id: None,
            description: "Unknown".to_string(),
            adapter_hint: None,
        };

        let json = serde_json::to_string(&port).expect("serialize ScannedPort");
        let back: ScannedPort = serde_json::from_str(&json).expect("deserialize ScannedPort");
        assert_eq!(port, back);
    }

    // -- scan_os_ports runs without panicking --------------------------------

    #[test]
    fn scan_os_ports_does_not_panic() {
        // This test verifies that scan_os_ports() completes without panicking,
        // regardless of whether any serial ports are present on the host.
        let result = scan_os_ports();
        // We accept both Ok and Err (e.g., in CI with no serial ports).
        // The important thing is that it does not panic.
        match result {
            Ok(ports) => {
                // If we got ports, verify deterministic sort order.
                for window in ports.windows(2) {
                    let a = &window[0];
                    let b = &window[1];
                    // Ports with stable_id should come first.
                    if a.stable_id.is_none() && b.stable_id.is_some() {
                        panic!("sort invariant violated: {:?} before {:?}", a, b);
                    }
                    if a.stable_id.is_some() && b.stable_id.is_some() {
                        assert!(
                            a.port_name <= b.port_name,
                            "port_name sort violated: {:?} before {:?}",
                            a.port_name,
                            b.port_name
                        );
                    }
                }
            }
            Err(_) => {
                // Acceptable: no serial subsystem available.
            }
        }
    }
}
