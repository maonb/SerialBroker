//! Persistent user configuration for SerialBroker GUI.
//!
//! Stores user-created sessions, saved virtual port definitions, and UI layout
//! preferences as atomic JSON at `$XDG_CONFIG_HOME/serialbroker/gui.json`
//! (mode `0600` on Unix). Never stores sudo passwords.

use broker_core::{
    DataBits, FlowControl, FramingMode, Parity, PortConfig, StopBits, VirtualPortKind,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current config schema version for forward migrations.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// Maximum number of send-bar history items persisted.
pub const MAX_SEND_HISTORY: usize = 100;

/// Default terminal monospace font size in logical points.
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = 13.5;

/// Minimum allowed terminal font size.
pub const MIN_TERMINAL_FONT_SIZE: f32 = 8.0;

/// Maximum allowed terminal font size.
pub const MAX_TERMINAL_FONT_SIZE: f32 = 32.0;

/// Clamp a terminal font size to the valid range, falling back to the default on non-finite values.
pub fn clamp_terminal_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE)
    } else {
        DEFAULT_TERMINAL_FONT_SIZE
    }
}

/// Framing mode choice persisted in GUI profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FramingChoice {
    #[default]
    Raw,
    Line,
    Cobs,
    LengthPrefix,
}

impl FramingChoice {
    /// Convert GUI framing selection into the frozen core `FramingMode`.
    pub fn into_framing_mode(self) -> FramingMode {
        match self {
            FramingChoice::Raw => FramingMode::Raw,
            FramingChoice::Line => FramingMode::Line { delimiter: b'\n' },
            FramingChoice::Cobs => FramingMode::Cobs,
            FramingChoice::LengthPrefix => FramingMode::LengthPrefix { header_bytes: 2 },
        }
    }
}

/// Persisted line ending choice (mirrors `terminal::LineEnding`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineEndingChoice {
    #[default]
    Cr,
    Lf,
    CrLf,
}

/// Active tab in the left Activity Rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RailTab {
    #[default]
    Sessions,
    Ports,
    VirtualPorts,
}

/// Active tab in the bottom dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DockTab {
    #[default]
    Send,
    PacketLog,
    Events,
}

/// Persisted UI layout and preferences.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub active_rail: RailTab,
    pub dock_open: bool,
    pub dock_height: f32,
    pub active_dock: DockTab,
    pub show_legacy_ports: bool,
    pub target_fps: u32,
    pub terminal_font_size: f32,
    /// Soft-wrap long lines to fit the terminal viewport (OFF enables horizontal scroll).
    pub terminal_wrap: bool,
    /// Annotate Send-bar and external client TX payloads in the primary terminal view.
    pub show_tx_in_terminal: bool,
    /// Wrap long lines in the Packet Log tab (OFF enables horizontal scroll).
    pub packet_log_wrap: bool,
    /// Session-only developer flag; NEVER persisted to `gui.json`.
    #[serde(skip)]
    pub mock_mode: bool,
    pub auto_connect_last: bool,
    pub confirm_on_exit: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sidebar_open: true,
            sidebar_width: 268.0,
            active_rail: RailTab::Sessions,
            dock_open: false,
            dock_height: 180.0,
            active_dock: DockTab::Send,
            show_legacy_ports: false,
            target_fps: 60,
            terminal_font_size: DEFAULT_TERMINAL_FONT_SIZE,
            terminal_wrap: true,
            show_tx_in_terminal: false,
            packet_log_wrap: true,
            mock_mode: false,
            auto_connect_last: false,
            confirm_on_exit: true,
        }
    }
}

/// A saved virtual port definition belonging to a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedVirtualPort {
    pub id: String,
    pub kind: VirtualPortKind,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default = "default_true")]
    pub auto_activate: bool,
    #[serde(default)]
    pub was_active: bool,
    #[serde(default)]
    pub remember_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

fn default_true() -> bool {
    true
}

impl SavedVirtualPort {
    /// Return a sanitized clone where `token` is stripped if `remember_token` is false.
    pub fn sanitized_for_disk(&self) -> Self {
        let mut copy = self.clone();
        if !copy.remember_token {
            copy.token = None;
        }
        copy
    }

    /// Convert into `broker_core::VirtualPortSpec`.
    pub fn to_spec(&self) -> broker_core::VirtualPortSpec {
        broker_core::VirtualPortSpec {
            id: self.id.clone(),
            kind: self.kind.clone(),
            read_only: self.read_only,
        }
    }
}

/// A PuTTY-style saved serial session profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionProfile {
    pub id: String,
    pub name: String,
    pub favorite: bool,
    pub color_tag: [u8; 3],
    pub port_path: String,
    pub stable_id: Option<String>,
    pub prefer_stable_id: bool,
    pub baud_rate: u32,
    pub data_bits: DataBits,
    pub parity: Parity,
    pub stop_bits: StopBits,
    pub flow_control: FlowControl,
    pub framing: FramingChoice,
    pub line_ending: LineEndingChoice,
    pub local_echo: bool,
    pub auto_connect: bool,
    pub auto_reconnect: bool,
    pub wait_for_device: bool,
    pub virtual_ports: Vec<SavedVirtualPort>,
}

impl Default for SessionProfile {
    fn default() -> Self {
        Self {
            id: format!("sess-{}", unix_millis()),
            name: "New Session".to_string(),
            favorite: false,
            color_tag: [56, 189, 248],
            port_path: "/dev/ttyUSB0".to_string(),
            stable_id: None,
            prefer_stable_id: true,
            baud_rate: 115_200,
            data_bits: DataBits::Eight,
            parity: Parity::None,
            stop_bits: StopBits::One,
            flow_control: FlowControl::None,
            framing: FramingChoice::Raw,
            line_ending: LineEndingChoice::Cr,
            local_echo: false,
            auto_connect: false,
            auto_reconnect: true,
            wait_for_device: false,
            virtual_ports: Vec::new(),
        }
    }
}

impl SessionProfile {
    /// Effective port path to open (prefers `stable_id` when enabled, non-empty, and present on disk).
    pub fn effective_port_path(&self) -> &str {
        if self.prefer_stable_id {
            if let Some(ref stable) = self.stable_id {
                let trimmed = stable.trim();
                if !trimmed.is_empty() && Path::new(trimmed).exists() {
                    return trimmed;
                }
            }
        }
        self.port_path.as_str()
    }

    /// Short serial format string like `8N1`.
    pub fn serial_short_label(&self) -> String {
        let d = match self.data_bits {
            DataBits::Five => '5',
            DataBits::Six => '6',
            DataBits::Seven => '7',
            DataBits::Eight => '8',
        };
        let p = match self.parity {
            Parity::None => 'N',
            Parity::Odd => 'O',
            Parity::Even => 'E',
        };
        let s = match self.stop_bits {
            StopBits::One => "1",
            StopBits::Two => "2",
        };
        format!("{d}{p}{s}")
    }

    /// Build a `broker_core::PortConfig` from this profile.
    pub fn to_port_config(&self, override_port: Option<&str>) -> PortConfig {
        let port_name = override_port
            .unwrap_or_else(|| self.effective_port_path())
            .trim()
            .to_string();
        PortConfig {
            port_name,
            baud_rate: self.baud_rate,
            data_bits: self.data_bits,
            parity: self.parity,
            stop_bits: self.stop_bits,
            flow_control: self.flow_control,
            framing: self.framing.into_framing_mode(),
            ..PortConfig::default()
        }
    }

    /// Copy-pastable `serialbroker` CLI command for this session.
    pub fn to_cli_command(&self) -> String {
        format!(
            "serialbroker up --port {} --baud {}",
            self.effective_port_path(),
            self.baud_rate
        )
    }
}

/// Top-level persisted GUI configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub ui: UiPrefs,
    pub sessions: Vec<SessionProfile>,
    pub last_session_id: Option<String>,
    pub send_history: VecDeque<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            ui: UiPrefs::default(),
            sessions: Vec::new(),
            last_session_id: None,
            send_history: VecDeque::new(),
        }
    }
}

impl AppConfig {
    /// Push a command to bounded send history (deduplicating consecutive entries).
    pub fn push_send_history(&mut self, cmd: String) {
        if cmd.is_empty() {
            return;
        }
        if self.send_history.back().map(|s| s.as_str()) == Some(cmd.as_str()) {
            return;
        }
        if self.send_history.len() >= MAX_SEND_HISTORY {
            self.send_history.pop_front();
        }
        self.send_history.push_back(cmd);
    }

    /// Return a sanitized clone ready for disk persistence.
    pub fn sanitized_for_disk(&self) -> Self {
        let mut copy = self.clone();
        copy.schema_version = CONFIG_SCHEMA_VERSION;
        for s in &mut copy.sessions {
            s.virtual_ports = s
                .virtual_ports
                .iter()
                .map(SavedVirtualPort::sanitized_for_disk)
                .collect();
        }
        copy
    }
}

/// Resolve the OS-appropriate config file path (`gui.json`).
pub fn default_config_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("SerialBroker").join("gui.json");
        }
        std::env::temp_dir().join("serialbroker-gui.json")
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("SerialBroker")
                .join("gui.json");
        }
        std::env::temp_dir().join("serialbroker-gui.json")
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("serialbroker").join("gui.json");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".config")
                .join("serialbroker")
                .join("gui.json");
        }
        std::env::temp_dir().join("serialbroker-gui.json")
    }
}

/// Load `AppConfig` from `path`.
///
/// If the file does not exist, returns `AppConfig::default()`.
/// If the file is corrupted, renames it to `gui.json.bak-<ts>` and returns
/// `AppConfig::default()` along with a user-facing warning message.
pub fn load_config(path: &Path) -> (AppConfig, Option<String>) {
    if !path.exists() {
        return (AppConfig::default(), None);
    }

    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return (
                AppConfig::default(),
                Some(format!("Failed to read config {}: {e}", path.display())),
            );
        }
    };

    match serde_json::from_str::<AppConfig>(&raw) {
        Ok(mut cfg) => {
            cfg.schema_version = CONFIG_SCHEMA_VERSION;
            (cfg, None)
        }
        Err(e) => {
            let bak_name = format!(
                "{}.bak-{}",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("gui.json"),
                unix_millis()
            );
            let bak_path = path.with_file_name(bak_name);
            let _ = std::fs::rename(path, &bak_path);
            (
                AppConfig::default(),
                Some(format!(
                    "Corrupt config backed up to {} ({e})",
                    bak_path.display()
                )),
            )
        }
    }
}

/// Atomically persist `AppConfig` to `path` (write `.tmp` -> sync -> chmod 0600 -> rename).
///
/// Merges sessions created by other concurrent SerialBroker instances while respecting
/// `deleted_session_ids` explicitly removed in this instance.
pub fn save_config_atomic(
    path: &Path,
    cfg: &AppConfig,
    deleted_session_ids: &[String],
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config dir {}: {e}", parent.display()))?;
    }

    let mut sanitized = cfg.sanitized_for_disk();
    if path.exists() {
        if let Ok(existing_raw) = std::fs::read_to_string(path) {
            if let Ok(disk_cfg) = serde_json::from_str::<AppConfig>(&existing_raw) {
                for disk_sess in disk_cfg.sessions {
                    let was_deleted = deleted_session_ids.iter().any(|d| d == &disk_sess.id);
                    if !was_deleted && !sanitized.sessions.iter().any(|s| s.id == disk_sess.id) {
                        sanitized.sessions.push(disk_sess);
                    }
                }
            }
        }
    }
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| format!("Failed to serialize config: {e}"))?;

    let tmp_path = path.with_extension(format!("json.tmp-{}", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed to create temp config {}: {e}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        file.write_all(json.as_bytes())
            .map_err(|e| format!("Failed to write temp config: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Failed to sync temp config: {e}"))?;
    }

    std::fs::rename(&tmp_path, path)
        .map_err(|e| format!("Failed to commit config {}: {e}", path.display()))?;
    Ok(())
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_and_token_redaction() {
        let dir = std::env::temp_dir().join(format!("sb-cfg-test-{}", unix_millis()));
        let path = dir.join("gui.json");

        let mut cfg = AppConfig::default();
        let mut sess = SessionProfile {
            name: "K3 console".to_string(),
            baud_rate: 921_600,
            ..SessionProfile::default()
        };
        sess.virtual_ports.push(SavedVirtualPort {
            id: "maoK3".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 2999 },
            read_only: false,
            auto_activate: true,
            was_active: true,
            remember_token: false,
            token: Some("secret-should-not-persist".to_string()),
        });
        sess.virtual_ports.push(SavedVirtualPort {
            id: "ro-mon".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 3000 },
            read_only: true,
            auto_activate: false,
            was_active: false,
            remember_token: true,
            token: Some("kept-token".to_string()),
        });
        cfg.sessions.push(sess);

        save_config_atomic(&path, &cfg, &[]).expect("save should succeed");
        let (loaded, warn) = load_config(&path);
        assert!(warn.is_none());
        assert_eq!(loaded.sessions.len(), 1);
        assert_eq!(loaded.sessions[0].name, "K3 console");
        assert_eq!(loaded.sessions[0].baud_rate, 921_600);
        assert_eq!(loaded.sessions[0].virtual_ports.len(), 2);
        assert_eq!(loaded.sessions[0].virtual_ports[0].token, None);
        assert_eq!(
            loaded.sessions[0].virtual_ports[1].token.as_deref(),
            Some("kept-token")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_is_backed_up_and_recovers() {
        let dir = std::env::temp_dir().join(format!("sb-cfg-corrupt-{}", unix_millis()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gui.json");
        std::fs::write(&path, "{ not valid json").unwrap();

        let (loaded, warn) = load_config(&path);
        assert!(warn.is_some());
        assert!(loaded.sessions.is_empty());
        assert!(!path.exists(), "corrupt file should have been renamed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mock_mode_is_never_persisted_or_loaded_from_disk() {
        let dir = std::env::temp_dir().join(format!("sb-cfg-mock-{}", unix_millis()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gui.json");

        // Simulate legacy/stale gui.json with mock_mode: true
        std::fs::write(&path, r#"{"schema_version":1,"ui":{"mock_mode":true}}"#).unwrap();
        let (loaded, warn) = load_config(&path);
        assert!(warn.is_none());
        assert!(!loaded.ui.mock_mode, "mock_mode must always load as false");

        // Saving with mock_mode = true in memory must not write it to disk
        let mut cfg = AppConfig::default();
        cfg.ui.mock_mode = true;
        save_config_atomic(&path, &cfg, &[]).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("mock_mode"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
