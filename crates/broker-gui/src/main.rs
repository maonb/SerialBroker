//! SerialBroker GUI application (Worker App & QA Stream #2).
//!
//! This module implements the graphical user interface for SerialBroker,
//! providing real-time serial port monitoring, virtual port management,
//! and diagnostic capabilities.

use broker_core::diagnostics::export_diagnostic_bundle;
use broker_core::transport::ipc::IpcServer;
use broker_core::transport::scanner::{scan_os_ports, ScannedPort};
use broker_core::{
    BrokerError, BrokerEvent, BrokerHandle, BrokerStats, BrokerSubscriber, ConnectionState,
    FramingMode, SessionGuard, VirtualPortKind, VirtualPortSpec, CONTRACT_VERSION,
};
use bytes::Bytes;
use clap::Parser;
use eframe::egui;
use std::collections::VecDeque;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Minimum frames per second for UI updates.
pub const MIN_FPS: u32 = 30;

/// Maximum frames per second for UI updates.
pub const MAX_FPS: u32 = 60;

/// Maximum events to process per frame to prevent UI stalls.
pub const MAX_EVENTS_PER_FRAME: usize = 256;

/// Maximum log entries to retain in the GUI.
pub const MAX_GUI_LOG_ENTRIES: usize = 1000;

// ---------------------------------------------------------------------------
// Helper functions and enums
// ---------------------------------------------------------------------------

/// Clamp FPS value to the valid range [MIN_FPS, MAX_FPS].
pub fn clamp_fps(fps: u32) -> u32 {
    fps.clamp(MIN_FPS, MAX_FPS)
}

/// Calculate frame interval duration for the given FPS.
pub fn frame_interval(fps: u32) -> Duration {
    Duration::from_secs_f64(1.0 / clamp_fps(fps) as f64)
}

/// Display format for payload data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayFormat {
    Raw,
    Hex,
    Ascii,
}

/// Format payload bytes according to the specified display format.
pub fn format_payload(bytes: &[u8], fmt: DisplayFormat) -> String {
    match fmt {
        DisplayFormat::Raw => String::from_utf8_lossy(bytes).into_owned(),
        DisplayFormat::Hex => bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
        DisplayFormat::Ascii => bytes
            .iter()
            .map(|&b| {
                if (0x20..=0x7E).contains(&b) || b == b'\r' || b == b'\n' || b == b'\t' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// GUI data structures
// ---------------------------------------------------------------------------

/// A single log entry in the GUI.
#[derive(Debug, Clone)]
pub struct GuiLogEntry {
    pub seq: u64,
    pub text: String,
    pub payload: Option<Bytes>,
}

/// An active virtual port configuration.
#[derive(Debug, Clone)]
pub struct ActiveVirtualPort {
    pub spec: VirtualPortSpec,
    pub endpoint_label: String,
}

/// Framing mode choice for the GUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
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

// ---------------------------------------------------------------------------
// Main application state
// ---------------------------------------------------------------------------

/// Main application state for SerialBroker GUI.
pub struct SerialBrokerApp {
    /// Tokio runtime for async operations.
    _runtime: Option<tokio::runtime::Runtime>,
    /// Target frames per second.
    target_fps: u32,
    /// Scanned serial ports.
    scanned_ports: Vec<ScannedPort>,
    /// Selected port name.
    selected_port: String,
    /// Baud rate for connection.
    baud_rate: u32,
    /// Framing mode choice.
    framing_choice: FramingChoice,
    /// Mock mode flag.
    mock_mode: bool,
    /// Current connection state.
    connection_state: ConnectionState,
    /// Broker statistics.
    stats: BrokerStats,
    /// Log entries (bounded).
    logs: VecDeque<GuiLogEntry>,
    /// Display format for payloads.
    display_format: DisplayFormat,
    /// Filter text for log search.
    filter_text: String,
    /// Active virtual ports.
    virtual_ports: Vec<ActiveVirtualPort>,
    /// New virtual port ID.
    new_vport_id: String,
    /// New virtual port TCP port.
    new_vport_tcp_port: u16,
    /// New virtual port Unix socket path.
    new_vport_unix_path: String,
    /// Use Unix socket for new virtual port.
    new_vport_use_unix: bool,
    /// Read-only flag for new virtual port.
    new_vport_read_only: bool,
    /// Session token for new virtual port.
    new_vport_token: String,
    /// TX input text.
    tx_input: String,
    /// Status message.
    status_message: String,
    /// Broker handle for sending commands.
    _handle: Option<BrokerHandle>,
    /// Event subscriber.
    subscriber: Option<BrokerSubscriber>,
    /// Active IPC servers.
    _ipc_servers: Vec<IpcServer>,
    /// Session guard to keep broker alive.
    _session_guard: Option<SessionGuard>,
}

impl SerialBrokerApp {
    /// Create a new headless app instance for testing.
    pub fn new_headless(fps: u32) -> Self {
        Self {
            _runtime: None,
            target_fps: clamp_fps(fps),
            scanned_ports: Vec::new(),
            selected_port: String::new(),
            baud_rate: 115_200,
            framing_choice: FramingChoice::default(),
            mock_mode: false,
            connection_state: ConnectionState::Disconnected,
            stats: BrokerStats::default(),
            logs: VecDeque::with_capacity(MAX_GUI_LOG_ENTRIES),
            display_format: DisplayFormat::Raw,
            filter_text: String::new(),
            virtual_ports: Vec::new(),
            new_vport_id: String::new(),
            new_vport_tcp_port: 8080,
            new_vport_unix_path: String::new(),
            new_vport_use_unix: false,
            new_vport_read_only: false,
            new_vport_token: String::new(),
            tx_input: String::new(),
            status_message: "Ready".to_string(),
            _handle: None,
            subscriber: None,
            _ipc_servers: Vec::new(),
            _session_guard: None,
        }
    }

    /// Push a log entry, enforcing MAX_GUI_LOG_ENTRIES with DropOldest policy.
    pub fn push_log(&mut self, entry: GuiLogEntry) {
        if self.logs.len() >= MAX_GUI_LOG_ENTRIES {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }

    /// Get filtered and formatted log entries.
    pub fn filtered_logs(&self) -> Vec<String> {
        let filter_lower = self.filter_text.to_lowercase();
        self.logs
            .iter()
            .filter(|entry| {
                if filter_lower.is_empty() {
                    return true;
                }
                let text_lower = entry.text.to_lowercase();
                text_lower.contains(&filter_lower)
            })
            .map(|entry| {
                if let Some(ref payload) = entry.payload {
                    format!(
                        "{}: {}",
                        entry.text,
                        format_payload(payload, self.display_format)
                    )
                } else {
                    entry.text.clone()
                }
            })
            .collect()
    }

    /// Add a virtual port entry, rejecting empty or duplicate IDs.
    pub fn add_virtual_port_entry(
        &mut self,
        spec: VirtualPortSpec,
        endpoint_label: String,
    ) -> Result<(), BrokerError> {
        if spec.id.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "Virtual port ID cannot be empty".to_string(),
            ));
        }

        if self.virtual_ports.iter().any(|vp| vp.spec.id == spec.id) {
            return Err(BrokerError::InvalidConfig(format!(
                "Virtual port ID '{}' already exists",
                spec.id
            )));
        }

        self.virtual_ports.push(ActiveVirtualPort {
            spec,
            endpoint_label,
        });

        Ok(())
    }

    /// Remove a virtual port entry by ID. Returns true if found and removed.
    pub fn remove_virtual_port_entry(&mut self, id: &str) -> bool {
        let initial_len = self.virtual_ports.len();
        self.virtual_ports.retain(|vp| vp.spec.id != id);
        self.virtual_ports.len() < initial_len
    }

    /// Render the main UI.
    pub fn render_ui(&mut self, ctx: &egui::Context) {
        // Top bar
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("Contract: {}", CONTRACT_VERSION));
                ui.separator();

                let state_text = match self.connection_state {
                    ConnectionState::Disconnected => "Disconnected".to_string(),
                    ConnectionState::Connecting => "Connecting".to_string(),
                    ConnectionState::Connected => "Connected".to_string(),
                    ConnectionState::Reconnecting { attempt } => {
                        format!("Reconnecting ({})", attempt)
                    }
                };
                ui.label(format!("State: {}", state_text));
                ui.separator();

                ui.checkbox(&mut self.mock_mode, "Mock Mode");
                ui.separator();

                ui.label("FPS:");
                let mut fps = self.target_fps as i32;
                ui.add(egui::Slider::new(&mut fps, MIN_FPS as i32..=MAX_FPS as i32));
                self.target_fps = clamp_fps(fps.max(0) as u32);
                ui.separator();

                if ui.button("Export Diagnostics").clicked() {
                    let logs: Vec<String> = self.filtered_logs();
                    let output_path = std::env::temp_dir().join("serialbroker_diagnostics.txt");
                    match export_diagnostic_bundle(&output_path, &logs) {
                        Ok(path) => {
                            self.status_message =
                                format!("Diagnostics exported to {}", path.display());
                        }
                        Err(e) => {
                            self.status_message = format!("Export failed: {}", e);
                        }
                    }
                }
            });
        });

        // Left panel - Port scanner and connection controls
        egui::SidePanel::left("left_panel")
            .default_width(300.0)
            .show(ctx, |ui| {
                ui.heading("Port Scanner");
                if ui.button("Refresh Ports").clicked() {
                    match scan_os_ports() {
                        Ok(ports) => {
                            self.scanned_ports = ports;
                            self.status_message =
                                format!("Found {} ports", self.scanned_ports.len());
                        }
                        Err(e) => {
                            self.status_message = format!("Scan failed: {}", e);
                        }
                    }
                }

                ui.separator();

                egui::ScrollArea::vertical()
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for port in &self.scanned_ports {
                            let label = format!(
                                "{} - {}",
                                port.port_name,
                                port.stable_id.as_deref().unwrap_or(&port.description)
                            );
                            if ui
                                .selectable_label(self.selected_port == port.port_name, &label)
                                .clicked()
                            {
                                self.selected_port = port.port_name.clone();
                            }
                            if let Some(ref hint) = port.adapter_hint {
                                ui.small(format!("  Adapter: {}", hint));
                            }
                        }
                    });

                ui.separator();
                ui.heading("Connection Settings");

                ui.label("Baud Rate:");
                egui::ComboBox::from_id_salt("baud_combo")
                    .selected_text(format!("{}", self.baud_rate))
                    .show_ui(ui, |ui| {
                        for baud in &[9600, 115_200, 921_600, 3_000_000] {
                            if ui
                                .selectable_label(self.baud_rate == *baud, format!("{}", baud))
                                .clicked()
                            {
                                self.baud_rate = *baud;
                            }
                        }
                    });

                ui.label("Framing:");
                egui::ComboBox::from_id_salt("framing_combo")
                    .selected_text(format!("{:?}", self.framing_choice))
                    .show_ui(ui, |ui| {
                        for choice in &[
                            FramingChoice::Raw,
                            FramingChoice::Line,
                            FramingChoice::Cobs,
                            FramingChoice::LengthPrefix,
                        ] {
                            if ui
                                .selectable_label(
                                    self.framing_choice == *choice,
                                    format!("{:?}", choice),
                                )
                                .clicked()
                            {
                                self.framing_choice = *choice;
                            }
                        }
                    });

                ui.separator();

                if ui.button("Connect").clicked() {
                    let framing = self.framing_choice.into_framing_mode();
                    self.status_message = format!(
                        "Connect requested: {} @ {} ({:?})",
                        self.selected_port, self.baud_rate, framing
                    );
                }
                ui.add_enabled_ui(
                    self.connection_state != ConnectionState::Disconnected,
                    |ui| {
                        if ui.button("Disconnect").clicked() {
                            self.status_message = "Disconnect requested".to_string();
                        }
                    },
                );
            });

        // Right panel - Virtual ports
        egui::SidePanel::right("right_panel")
            .default_width(280.0)
            .show(ctx, |ui| {
                ui.heading("Virtual Ports");

                ui.label("New Port ID:");
                ui.text_edit_singleline(&mut self.new_vport_id);

                ui.checkbox(&mut self.new_vport_use_unix, "Use Unix Socket");

                if self.new_vport_use_unix {
                    ui.label("Socket Path:");
                    ui.text_edit_singleline(&mut self.new_vport_unix_path);
                } else {
                    ui.label("TCP Port:");
                    ui.add(egui::DragValue::new(&mut self.new_vport_tcp_port).range(1024..=65535));
                }

                ui.checkbox(&mut self.new_vport_read_only, "Read Only");

                ui.label("Session Token (optional):");
                ui.add(egui::TextEdit::singleline(&mut self.new_vport_token).password(true));

                if ui.button("Add Virtual Port").clicked() {
                    let kind = if self.new_vport_use_unix {
                        VirtualPortKind::UnixSocket {
                            path: self.new_vport_unix_path.clone(),
                        }
                    } else {
                        VirtualPortKind::TcpLoopback {
                            port: self.new_vport_tcp_port,
                        }
                    };

                    let spec = VirtualPortSpec {
                        id: self.new_vport_id.clone(),
                        kind,
                        read_only: self.new_vport_read_only,
                    };

                    let endpoint_label = if self.new_vport_use_unix {
                        self.new_vport_unix_path.clone()
                    } else {
                        format!("127.0.0.1:{}", self.new_vport_tcp_port)
                    };

                    match self.add_virtual_port_entry(spec, endpoint_label) {
                        Ok(()) => {
                            self.status_message =
                                format!("Added virtual port: {}", self.new_vport_id);
                            self.new_vport_id.clear();
                        }
                        Err(e) => {
                            self.status_message = format!("Add failed: {}", e);
                        }
                    }
                }

                ui.separator();
                ui.label("Active Virtual Ports:");

                egui::ScrollArea::vertical().show(ui, |ui| {
                    let mut to_remove = None;
                    for vp in &self.virtual_ports {
                        ui.horizontal(|ui| {
                            ui.label(&vp.spec.id);
                            if ui.button("Remove").clicked() {
                                to_remove = Some(vp.spec.id.clone());
                            }
                        });
                        ui.small(format!("  {}", vp.endpoint_label));
                    }
                    if let Some(id) = to_remove {
                        self.remove_virtual_port_entry(&id);
                        self.status_message = format!("Removed virtual port: {}", id);
                    }
                });
            });

        // Bottom panel - Status
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.label(&self.status_message);
        });

        // Central panel - Stats, logs, and TX input
        egui::CentralPanel::default().show(ctx, |ui| {
            // Stats bar
            ui.horizontal(|ui| {
                ui.label(format!("RX: {} bytes", self.stats.rx_bytes));
                ui.separator();
                ui.label(format!("TX: {} bytes", self.stats.tx_bytes));
                ui.separator();
                ui.label(format!("Readers: {}", self.stats.active_readers));
                ui.separator();
                ui.label(format!("Dropped: {}", self.stats.dropped_rx_events));
            });

            ui.separator();

            // Display format and filter
            ui.horizontal(|ui| {
                ui.label("Display:");
                ui.radio_value(&mut self.display_format, DisplayFormat::Raw, "Raw");
                ui.radio_value(&mut self.display_format, DisplayFormat::Hex, "Hex");
                ui.radio_value(&mut self.display_format, DisplayFormat::Ascii, "ASCII");

                ui.separator();
                ui.label("Filter:");
                ui.text_edit_singleline(&mut self.filter_text);
            });

            ui.separator();

            // Log viewer
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    let logs = self.filtered_logs();
                    for log in logs {
                        ui.label(&log);
                    }
                });

            ui.separator();

            // TX input
            ui.horizontal(|ui| {
                ui.label("TX:");
                let response = ui.text_edit_singleline(&mut self.tx_input);
                if response.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                    && !self.tx_input.is_empty()
                {
                    self.status_message = format!("TX: {}", self.tx_input);
                    self.tx_input.clear();
                }
            });
        });
    }
}

impl eframe::App for SerialBrokerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request repaint at target FPS
        ctx.request_repaint_after(frame_interval(self.target_fps));

        // Drain events (non-blocking)
        if let Some(mut subscriber) = self.subscriber.take() {
            let mut drained = Vec::new();
            while drained.len() < MAX_EVENTS_PER_FRAME {
                match subscriber.try_recv() {
                    Some(event) => drained.push(event),
                    None => break,
                }
            }
            self.subscriber = Some(subscriber);

            for event in drained {
                match event {
                    BrokerEvent::StateChanged(state) => {
                        self.connection_state = state;
                    }
                    BrokerEvent::RxData { seq, payload, .. } => {
                        let text = format!("[{}] RX", seq);
                        self.push_log(GuiLogEntry {
                            seq,
                            text,
                            payload: Some(payload),
                        });
                    }
                    BrokerEvent::TxAck {
                        client_id,
                        bytes_written,
                    } => {
                        self.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("[{}] TX ACK: {} bytes", client_id, bytes_written),
                            payload: None,
                        });
                    }
                    BrokerEvent::StatusSnapshot { state, stats } => {
                        self.connection_state = state;
                        self.stats = stats;
                    }
                    BrokerEvent::Error { message, .. } => {
                        self.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("Error: {}", message),
                            payload: None,
                        });
                    }
                    _ => {}
                }
            }
        }

        // Render UI
        self.render_ui(ctx);
    }
}

// ---------------------------------------------------------------------------
// CLI and main entry point
// ---------------------------------------------------------------------------

/// Command-line arguments for SerialBroker GUI.
#[derive(Parser, Debug)]
#[command(name = "serialbroker-gui", about = "SerialBroker GUI Application")]
struct Cli {
    /// Enable mock mode for testing without hardware.
    #[arg(long)]
    mock: bool,

    /// Target frames per second (30-60).
    #[arg(long, default_value = "60")]
    fps: u32,
}

fn main() -> eframe::Result<()> {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Parse CLI arguments
    let cli = Cli::parse();

    // Create native options
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    // Run the app
    eframe::run_native(
        "SerialBroker",
        native_options,
        Box::new(move |_cc| {
            let mut app = SerialBrokerApp::new_headless(cli.fps);
            app.mock_mode = cli.mock;
            Ok(Box::new(app))
        }),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clamp_fps_bounds() {
        assert_eq!(clamp_fps(0), MIN_FPS);
        assert_eq!(clamp_fps(15), MIN_FPS);
        assert_eq!(clamp_fps(29), MIN_FPS);
        assert_eq!(clamp_fps(30), 30);
        assert_eq!(clamp_fps(45), 45);
        assert_eq!(clamp_fps(60), 60);
        assert_eq!(clamp_fps(61), MAX_FPS);
        assert_eq!(clamp_fps(120), MAX_FPS);
        assert_eq!(clamp_fps(u32::MAX), MAX_FPS);
    }

    #[test]
    fn test_frame_interval_bounds() {
        let interval_30 = frame_interval(30);
        let interval_60 = frame_interval(60);

        // 30 FPS = ~33.33ms
        assert!(interval_30.as_secs_f64() > 0.033 && interval_30.as_secs_f64() < 0.034);

        // 60 FPS = ~16.67ms
        assert!(interval_60.as_secs_f64() > 0.016 && interval_60.as_secs_f64() < 0.017);

        // Out of bounds values should be clamped
        let interval_low = frame_interval(10);
        let interval_high = frame_interval(120);

        assert_eq!(interval_low, interval_30);
        assert_eq!(interval_high, interval_60);
    }

    #[test]
    fn test_push_log_enforces_max_entries() {
        let mut app = SerialBrokerApp::new_headless(60);

        // Push more than MAX_GUI_LOG_ENTRIES
        for i in 0..(MAX_GUI_LOG_ENTRIES + 100) {
            app.push_log(GuiLogEntry {
                seq: i as u64,
                text: format!("Log entry {}", i),
                payload: None,
            });
        }

        // Should have exactly MAX_GUI_LOG_ENTRIES entries
        assert_eq!(app.logs.len(), MAX_GUI_LOG_ENTRIES);

        // First entry should be 100 (first 100 were dropped)
        assert_eq!(app.logs.front().map(|e| e.seq), Some(100));

        // Last entry should be MAX_GUI_LOG_ENTRIES + 99
        assert_eq!(
            app.logs.back().map(|e| e.seq),
            Some((MAX_GUI_LOG_ENTRIES + 99) as u64)
        );
    }

    #[test]
    fn test_format_payload_raw() {
        let bytes = b"Hello, World!";
        let result = format_payload(bytes, DisplayFormat::Raw);
        assert_eq!(result, "Hello, World!");
    }

    #[test]
    fn test_format_payload_hex() {
        let bytes = &[0x48, 0x65, 0x6C, 0x6C, 0x6F];
        let result = format_payload(bytes, DisplayFormat::Hex);
        assert_eq!(result, "48 65 6C 6C 6F");
    }

    #[test]
    fn test_format_payload_ascii() {
        let bytes = &[0x48, 0x65, 0x6C, 0x6C, 0x6F, 0x00, 0x0A, 0x0D, 0x09, 0xFF];
        let result = format_payload(bytes, DisplayFormat::Ascii);
        assert_eq!(result, "Hello.\n\r\t.");
    }

    #[test]
    fn test_filtered_logs_substring_filtering() {
        let mut app = SerialBrokerApp::new_headless(60);

        app.push_log(GuiLogEntry {
            seq: 1,
            text: "Error: connection failed".to_string(),
            payload: None,
        });

        app.push_log(GuiLogEntry {
            seq: 2,
            text: "Info: connection established".to_string(),
            payload: None,
        });

        app.push_log(GuiLogEntry {
            seq: 3,
            text: "Debug: packet received".to_string(),
            payload: None,
        });

        // No filter - should return all
        app.filter_text = String::new();
        assert_eq!(app.filtered_logs().len(), 3);

        // Filter for "connection"
        app.filter_text = "connection".to_string();
        let filtered = app.filtered_logs();
        assert_eq!(filtered.len(), 2);
        assert!(filtered[0].contains("connection failed"));
        assert!(filtered[1].contains("connection established"));

        // Filter for "ERROR" (case insensitive)
        app.filter_text = "ERROR".to_string();
        let filtered = app.filtered_logs();
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].contains("Error"));

        // Filter for non-existent
        app.filter_text = "xyz123".to_string();
        assert_eq!(app.filtered_logs().len(), 0);
    }

    #[test]
    fn test_add_virtual_port_entry_validation() {
        let mut app = SerialBrokerApp::new_headless(60);

        // Empty ID should fail
        let spec = VirtualPortSpec {
            id: "".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 8080 },
            read_only: false,
        };
        let result = app.add_virtual_port_entry(spec, "127.0.0.1:8080".to_string());
        assert!(result.is_err());

        // Whitespace-only ID should fail
        let spec = VirtualPortSpec {
            id: "   ".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 8081 },
            read_only: false,
        };
        let result = app.add_virtual_port_entry(spec, "127.0.0.1:8081".to_string());
        assert!(result.is_err());

        // Valid ID should succeed
        let spec = VirtualPortSpec {
            id: "test-port".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 8082 },
            read_only: false,
        };
        let result = app.add_virtual_port_entry(spec, "127.0.0.1:8082".to_string());
        assert!(result.is_ok());
        assert_eq!(app.virtual_ports.len(), 1);

        // Duplicate ID should fail
        let spec = VirtualPortSpec {
            id: "test-port".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 8083 },
            read_only: false,
        };
        let result = app.add_virtual_port_entry(spec, "127.0.0.1:8083".to_string());
        assert!(result.is_err());
        assert_eq!(app.virtual_ports.len(), 1);
    }

    #[test]
    fn test_remove_virtual_port_entry() {
        let mut app = SerialBrokerApp::new_headless(60);

        // Add a port
        let spec = VirtualPortSpec {
            id: "remove-test".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 9090 },
            read_only: false,
        };
        app.add_virtual_port_entry(spec, "127.0.0.1:9090".to_string())
            .unwrap_or_else(|_| unreachable!());

        assert_eq!(app.virtual_ports.len(), 1);

        // Remove non-existent port should return false
        assert!(!app.remove_virtual_port_entry("nonexistent"));
        assert_eq!(app.virtual_ports.len(), 1);

        // Remove existing port should return true
        assert!(app.remove_virtual_port_entry("remove-test"));
        assert_eq!(app.virtual_ports.len(), 0);

        // Remove again should return false
        assert!(!app.remove_virtual_port_entry("remove-test"));
        assert_eq!(app.virtual_ports.len(), 0);
    }

    #[test]
    fn test_headless_egui_render_smoke() {
        let mut app = SerialBrokerApp::new_headless(60);

        // Add some test data
        app.push_log(GuiLogEntry {
            seq: 1,
            text: "Test log entry".to_string(),
            payload: Some(Bytes::from_static(b"test data")),
        });

        let spec = VirtualPortSpec {
            id: "smoke-test".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 7070 },
            read_only: false,
        };
        app.add_virtual_port_entry(spec, "127.0.0.1:7070".to_string())
            .unwrap_or_else(|_| unreachable!());

        // Run egui context - should not panic
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.render_ui(ctx);
        });

        // If we get here without panicking, the test passes
    }
}
