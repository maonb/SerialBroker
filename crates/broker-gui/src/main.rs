//! SerialBroker GUI application (Worker App & QA Stream #2).
//!
//! This module implements the graphical user interface for SerialBroker,
//! providing real-time serial port monitoring, virtual port management,
//! and diagnostic capabilities.

mod terminal;

use broker_core::diagnostics::export_diagnostic_bundle;
use broker_core::transport::ipc::IpcServer;
use broker_core::transport::scanner::{scan_os_ports, ScannedPort};
use broker_core::{
    BoundEndpoint, BrokerCommand, BrokerEngine, BrokerError, BrokerEvent, BrokerHandle,
    BrokerStats, BrokerSubscriber, ConnectionState, FramingMode, IpcAuthPolicy, MockSerialConfig,
    MockSerialDriver, MockSerialHandle, PortConfig, ReconnectPolicy, SessionGuard,
    TokioSerialTransport, VirtualPortKind, VirtualPortSpec, CONTRACT_VERSION,
};
use bytes::Bytes;
use clap::Parser;
use eframe::egui;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use terminal::{
    encode_terminal_event, normalize_paste_bytes, LineEnding, TermPos, TerminalBuffer,
    TerminalInputAction, TERMINAL_BG,
};

/// Global atomic counter for unique mock lockfile paths across parallel tests/instances.
static GUI_LOCK_COUNTER: AtomicU32 = AtomicU32::new(0);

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

/// Display format for payload data in Packet Log view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayFormat {
    Raw,
    Hex,
    Ascii,
}

/// Primary central workspace view mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Terminal,
    PacketLog,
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
    runtime: Option<tokio::runtime::Runtime>,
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
    /// Line ending sent when pressing Enter in the terminal.
    line_ending: LineEnding,
    /// Locally echo typed characters to the terminal buffer.
    local_echo: bool,
    /// Automatically scroll terminal to bottom on incoming data.
    auto_scroll: bool,
    /// Active central workspace mode (Terminal vs Packet Log).
    view_mode: ViewMode,
    /// Interactive VT100/ANSI terminal stream buffer.
    terminal: TerminalBuffer,
    /// Tracks whether the terminal pane currently holds keyboard focus.
    terminal_focused: bool,
    /// Request keyboard focus on the terminal pane on the next frame (e.g. after connect).
    focus_terminal_next_frame: bool,
    /// Anchor position while mouse-dragging a text selection in the terminal.
    drag_anchor: Option<TermPos>,
    /// True after requesting a clipboard paste via button/menu/middle-click/Shift+Insert.
    pending_paste: bool,
    /// Show left port-scanner/connection side panel.
    show_left_panel: bool,
    /// Show right virtual-ports side panel.
    show_right_panel: bool,
    /// Status message.
    status_message: String,
    /// Broker handle for sending commands.
    handle: Option<BrokerHandle>,
    /// Event subscriber.
    subscriber: Option<BrokerSubscriber>,
    /// Engine background task handle.
    engine_task: Option<tokio::task::JoinHandle<Result<(), BrokerError>>>,
    /// Mock driver loopback handle (kept alive during mock sessions).
    mock_handle: Option<MockSerialHandle>,
    /// Active IPC servers.
    ipc_servers: Vec<IpcServer>,
    /// Session guard to keep broker alive.
    session_guard: Option<SessionGuard>,
}

impl SerialBrokerApp {
    /// Create a new headless app instance for testing.
    pub fn new_headless(fps: u32) -> Self {
        Self {
            runtime: None,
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
            line_ending: LineEnding::default(),
            local_echo: false,
            auto_scroll: true,
            view_mode: ViewMode::default(),
            terminal: TerminalBuffer::new(),
            terminal_focused: false,
            focus_terminal_next_frame: false,
            drag_anchor: None,
            pending_paste: false,
            show_left_panel: true,
            show_right_panel: true,
            status_message: "Ready".to_string(),
            handle: None,
            subscriber: None,
            engine_task: None,
            mock_handle: None,
            ipc_servers: Vec::new(),
            session_guard: None,
        }
    }

    /// Create a live GUI app instance backed by a multi-threaded Tokio runtime.
    pub fn new_live(fps: u32, mock_mode: bool) -> Result<Self, BrokerError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(BrokerError::Io)?;

        let mut app = Self::new_headless(fps);
        app.runtime = Some(rt);
        app.mock_mode = mock_mode;

        if let Ok(ports) = scan_os_ports() {
            app.scanned_ports = ports;
        }

        if mock_mode {
            app.selected_port = "mock0".to_string();
            app.status_message = "Ready (Mock Mode)".to_string();
        } else if let Some(first) = app.scanned_ports.first() {
            app.selected_port = first.port_name.clone();
            app.status_message = format!("Found {} ports", app.scanned_ports.len());
        } else {
            app.status_message = "Ready (no serial ports detected)".to_string();
        }

        Ok(app)
    }

    /// Connect to the selected serial port (or mock loopback driver) and start `BrokerEngine`.
    pub fn connect(&mut self) -> Result<(), BrokerError> {
        if self.handle.is_some() {
            self.disconnect();
        }

        if self.runtime.is_none() {
            return Err(BrokerError::Transport(
                "Tokio runtime not initialized".to_string(),
            ));
        }

        let trimmed_port = self.selected_port.trim();
        let port_name = if self.mock_mode && trimmed_port.is_empty() {
            "mock0".to_string()
        } else {
            trimmed_port.to_string()
        };

        let cfg = PortConfig {
            port_name: port_name.clone(),
            baud_rate: self.baud_rate,
            framing: self.framing_choice.into_framing_mode(),
            ..PortConfig::default()
        };
        cfg.validate()?;

        let guard = if self.mock_mode {
            let lock_path = std::env::temp_dir().join(format!(
                "serialbroker-gui-mock-{}-{}.lock",
                std::process::id(),
                GUI_LOCK_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            SessionGuard::acquire_at(lock_path, &cfg.port_name)?
        } else {
            SessionGuard::acquire(&cfg.port_name)?
        };

        let (handle, join_handle, mock_handle) = {
            let rt = self.runtime.as_ref().ok_or_else(|| {
                BrokerError::Transport("Tokio runtime not initialized".to_string())
            })?;
            let _enter = rt.enter();

            if self.mock_mode {
                let mock_cfg = MockSerialConfig {
                    port_name: cfg.port_name.clone(),
                    baud_rate: cfg.baud_rate,
                    loopback: true,
                    ..MockSerialConfig::default()
                };
                let (driver, mock_handle) = MockSerialDriver::pair(mock_cfg)?;
                let (handle, join_handle) =
                    BrokerEngine::spawn(cfg.clone(), driver, ReconnectPolicy::default())?;
                (handle, join_handle, Some(mock_handle))
            } else {
                let transport = TokioSerialTransport::open(cfg.clone())?;
                let (handle, join_handle) =
                    BrokerEngine::spawn(cfg.clone(), transport, ReconnectPolicy::default())?;
                (handle, join_handle, None)
            }
        };

        let subscriber = handle.subscribe();
        self.session_guard = Some(guard);
        self.handle = Some(handle);
        self.engine_task = Some(join_handle);
        self.mock_handle = mock_handle;
        self.subscriber = Some(subscriber);
        self.selected_port = port_name.clone();
        self.connection_state = ConnectionState::Connected;
        self.focus_terminal_next_frame = true;
        self.status_message = if self.mock_mode {
            format!("Connected (Mock): {} @ {}", port_name, self.baud_rate)
        } else {
            format!("Connected: {} @ {}", port_name, self.baud_rate)
        };
        self.push_log(GuiLogEntry {
            seq: 0,
            text: self.status_message.clone(),
            payload: None,
        });

        Ok(())
    }

    /// Gracefully shut down active IPC virtual ports, the broker engine, and release `SessionGuard`.
    pub fn disconnect(&mut self) {
        let servers = std::mem::take(&mut self.ipc_servers);
        self.virtual_ports.clear();
        let handle = self.handle.take();
        let task = self.engine_task.take();

        if let Some(ref rt) = self.runtime {
            for server in servers {
                rt.block_on(server.shutdown());
            }
            if let Some(handle) = handle {
                let _ = rt.block_on(async {
                    tokio::time::timeout(Duration::from_secs(2), handle.shutdown()).await
                });
            }
            if let Some(task) = task {
                let abort_handle = task.abort_handle();
                if rt
                    .block_on(async { tokio::time::timeout(Duration::from_secs(2), task).await })
                    .is_err()
                {
                    abort_handle.abort();
                }
            }
        } else {
            drop(servers);
            drop(handle);
            if let Some(task) = task {
                task.abort();
            }
        }

        self.subscriber = None;
        self.mock_handle = None;
        self.session_guard = None;
        self.connection_state = ConnectionState::Disconnected;
        self.status_message = "Disconnected".to_string();
    }

    /// Bind and register a live IPC virtual port against the active broker session.
    pub fn add_live_virtual_port(
        &mut self,
        spec: VirtualPortSpec,
        token: Option<String>,
    ) -> Result<String, BrokerError> {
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

        let handle = self.handle.clone().ok_or_else(|| {
            BrokerError::InvalidConfig(
                "Connect to a serial port before adding a virtual port".to_string(),
            )
        })?;
        let server = {
            let rt = self.runtime.as_ref().ok_or_else(|| {
                BrokerError::Transport("Tokio runtime not initialized".to_string())
            })?;
            rt.block_on(IpcServer::bind(
                spec.clone(),
                handle.clone(),
                IpcAuthPolicy { token },
            ))?
        };

        let endpoint_label = match server.endpoint() {
            BoundEndpoint::TcpLoopback(addr) => addr.to_string(),
            BoundEndpoint::UnixSocket(path) => {
                if let Some(ref mut guard) = self.session_guard {
                    let _ = guard.register_resource(path.clone());
                }
                path.display().to_string()
            }
        };

        if let Err(err) = handle.try_send_command(BrokerCommand::AddVirtualPort(spec.clone())) {
            if let Some(ref rt) = self.runtime {
                rt.block_on(server.shutdown());
            }
            return Err(err);
        }

        if let Err(err) = self.add_virtual_port_entry(spec, endpoint_label.clone()) {
            if let Some(ref rt) = self.runtime {
                rt.block_on(server.shutdown());
            }
            return Err(err);
        }

        self.ipc_servers.push(server);
        Ok(endpoint_label)
    }

    /// Shut down and remove a live virtual port by ID. Returns true if found and removed.
    pub fn remove_live_virtual_port(&mut self, id: &str) -> bool {
        if let Some(pos) = self.ipc_servers.iter().position(|s| s.spec().id == id) {
            let server = self.ipc_servers.remove(pos);
            if let Some(ref rt) = self.runtime {
                rt.block_on(server.shutdown());
            }
        }
        if let Some(ref handle) = self.handle {
            let _ =
                handle.try_send_command(BrokerCommand::RemoveVirtualPort { id: id.to_string() });
        }
        self.remove_virtual_port_entry(id)
    }

    /// Send raw bytes directly through the active broker engine.
    pub fn send_raw_bytes(&mut self, bytes: &[u8]) -> Result<usize, BrokerError> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let handle = self
            .handle
            .as_ref()
            .ok_or_else(|| BrokerError::Transport("Not connected".to_string()))?;

        handle.try_send_command(BrokerCommand::Write {
            client_id: 0,
            payload: Bytes::copy_from_slice(bytes),
        })?;
        if self.local_echo {
            self.terminal.push_local_echo(bytes);
        }
        Ok(bytes.len())
    }

    /// Copy selected terminal text (or all terminal text when `force_all` or nothing is selected).
    fn copy_terminal_to_clipboard(&mut self, ctx: &egui::Context, force_all: bool) {
        if !force_all {
            if let Some(selected) = self.terminal.selected_text() {
                ctx.copy_text(selected);
                self.status_message = "Copied selection to clipboard".to_string();
                return;
            }
        }
        ctx.copy_text(self.terminal.plain_text());
        self.status_message = "Copied terminal output to clipboard".to_string();
    }

    /// Request clipboard paste from OS/viewport and focus the terminal pane.
    fn request_terminal_paste(&mut self, ctx: &egui::Context, terminal_id: egui::Id) {
        self.pending_paste = true;
        ctx.memory_mut(|m| m.request_focus(terminal_id));
        self.terminal_focused = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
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
                ui.toggle_value(&mut self.show_left_panel, "Ports");
                ui.toggle_value(&mut self.show_right_panel, "Virtual Ports");
                ui.separator();

                ui.selectable_value(&mut self.view_mode, ViewMode::Terminal, "Terminal");
                ui.selectable_value(&mut self.view_mode, ViewMode::PacketLog, "Packet Log");
                ui.separator();

                let (state_text, state_color) = match self.connection_state {
                    ConnectionState::Disconnected => {
                        ("○ Disconnected".to_string(), egui::Color32::GRAY)
                    }
                    ConnectionState::Connecting => (
                        "◌ Connecting".to_string(),
                        egui::Color32::from_rgb(210, 153, 34),
                    ),
                    ConnectionState::Connected => (
                        "● Connected".to_string(),
                        egui::Color32::from_rgb(63, 185, 80),
                    ),
                    ConnectionState::Reconnecting { attempt } => (
                        format!("◌ Reconnecting ({})", attempt),
                        egui::Color32::from_rgb(210, 153, 34),
                    ),
                };
                ui.colored_label(state_color, state_text);
                ui.separator();

                ui.checkbox(&mut self.mock_mode, "Mock Mode");
                ui.separator();

                ui.label("FPS:");
                let mut fps = self.target_fps as i32;
                ui.add(egui::Slider::new(&mut fps, MIN_FPS as i32..=MAX_FPS as i32));
                self.target_fps = clamp_fps(fps.max(0) as u32);
                ui.separator();

                ui.label(format!("Contract: {}", CONTRACT_VERSION));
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
        if self.show_left_panel {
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

                    ui.label("Port Path:");
                    ui.text_edit_singleline(&mut self.selected_port);

                    ui.label("Baud Rate:");
                    egui::ComboBox::from_id_salt("baud_combo")
                        .selected_text(format!("{}", self.baud_rate))
                        .show_ui(ui, |ui| {
                            for baud in &[
                                9600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600,
                                3_000_000,
                            ] {
                                if ui
                                    .selectable_label(self.baud_rate == *baud, format!("{}", baud))
                                    .clicked()
                                {
                                    self.baud_rate = *baud;
                                }
                            }
                        });

                    ui.label("Framing:");
                    let prev_framing = self.framing_choice;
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
                    if self.framing_choice != prev_framing {
                        if let Some(ref handle) = self.handle {
                            let mode = self.framing_choice.into_framing_mode();
                            if let Err(e) = handle.try_send_command(BrokerCommand::SetFraming(mode))
                            {
                                self.status_message = format!("Set framing failed: {}", e);
                            }
                        }
                    }

                    ui.separator();

                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(self.handle.is_none(), |ui| {
                            if ui.button("Connect").clicked() {
                                if let Err(e) = self.connect() {
                                    self.status_message = format!("Connect failed: {}", e);
                                    self.push_log(GuiLogEntry {
                                        seq: 0,
                                        text: format!("Connect error: {}", e),
                                        payload: None,
                                    });
                                }
                            }
                        });
                        ui.add_enabled_ui(
                            self.handle.is_some()
                                || self.connection_state != ConnectionState::Disconnected,
                            |ui| {
                                if ui.button("Disconnect").clicked() {
                                    self.disconnect();
                                }
                            },
                        );
                    });
                });
        }

        // Right panel - Virtual ports
        if self.show_right_panel {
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
                        ui.add(
                            egui::DragValue::new(&mut self.new_vport_tcp_port).range(1024..=65535),
                        );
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

                        let token = if self.new_vport_token.trim().is_empty() {
                            None
                        } else {
                            Some(self.new_vport_token.clone())
                        };

                        match self.add_live_virtual_port(spec, token) {
                            Ok(endpoint) => {
                                self.status_message = format!(
                                    "Added virtual port '{}' at {}",
                                    self.new_vport_id, endpoint
                                );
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
                            self.remove_live_virtual_port(&id);
                            self.status_message = format!("Removed virtual port: {}", id);
                        }
                    });
                });
        }

        // Bottom panel - Status
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.label(&self.status_message);
        });

        // Central panel - Stats + Interactive Terminal or Packet Log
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

            match self.view_mode {
                ViewMode::Terminal => {
                    let terminal_id = ui.make_persistent_id("serial_terminal_pane");
                    let should_auto_focus = self.focus_terminal_next_frame
                        || (self.handle.is_some()
                            && ctx.memory(|m| m.focused().is_none() && !m.any_popup_open()));
                    if should_auto_focus {
                        self.focus_terminal_next_frame = false;
                        ctx.memory_mut(|m| m.request_focus(terminal_id));
                    }
                    let is_focused = ctx.memory(|m| m.has_focus(terminal_id));
                    self.terminal_focused = is_focused;

                    ui.horizontal(|ui| {
                        if is_focused {
                            ui.colored_label(
                                egui::Color32::from_rgb(56, 189, 248),
                                "● Terminal Ready",
                            );
                        } else {
                            ui.label("Click terminal to type");
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Clear").clicked() {
                                self.terminal.clear();
                            }
                            if ui
                                .button("Paste")
                                .on_hover_text(
                                    "Paste clipboard into serial port (Ctrl+V / Shift+Insert)",
                                )
                                .clicked()
                            {
                                self.request_terminal_paste(ctx, terminal_id);
                            }
                            if ui
                                .button("Copy")
                                .on_hover_text("Copy selection or all (Ctrl+Shift+C / Ctrl+Insert)")
                                .clicked()
                            {
                                self.copy_terminal_to_clipboard(ctx, false);
                            }
                            ui.checkbox(&mut self.auto_scroll, "Auto-scroll");
                            ui.checkbox(&mut self.local_echo, "Echo");
                            egui::ComboBox::from_id_salt("line_ending_combo")
                                .width(88.0)
                                .selected_text(self.line_ending.label())
                                .show_ui(ui, |ui| {
                                    for ending in
                                        &[LineEnding::Cr, LineEnding::Lf, LineEnding::CrLf]
                                    {
                                        ui.selectable_value(
                                            &mut self.line_ending,
                                            *ending,
                                            ending.label(),
                                        );
                                    }
                                });
                            ui.small(format!(
                                "Ln {}, Col {}",
                                self.terminal.line_count(),
                                self.terminal.cursor_col() + 1
                            ));
                        });
                    });

                    ui.separator();

                    let border_color = if is_focused {
                        egui::Color32::from_rgb(56, 189, 248)
                    } else {
                        egui::Color32::from_rgb(48, 54, 61)
                    };

                    let font_size = 13.5_f32;
                    let font_id = egui::FontId::monospace(font_size);
                    let (char_width, row_height) = ui.fonts(|f| {
                        (
                            f.glyph_width(&font_id, 'M').max(1.0),
                            f.row_height(&font_id).max(12.0),
                        )
                    });
                    let total_rows = self.terminal.line_count().max(1);

                    let mut first_row_top = ui.cursor().top();
                    let mut content_left = ui.cursor().left();
                    let mut visible_start = 0usize;

                    let scroll_out = egui::Frame::NONE
                        .fill(TERMINAL_BG)
                        .stroke(egui::Stroke::new(1.5_f32, border_color))
                        .corner_radius(4.0)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("terminal_scroll")
                                .auto_shrink([false, false])
                                .stick_to_bottom(self.auto_scroll)
                                .show_rows(ui, row_height, total_rows, |ui, row_range| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    visible_start = row_range.start;
                                    first_row_top = ui.cursor().top();
                                    content_left = ui.cursor().left();
                                    for row_idx in row_range {
                                        let job = self
                                            .terminal
                                            .build_row_layout_job(row_idx, font_size, is_focused);
                                        ui.add(
                                            egui::Label::new(job)
                                                .selectable(false)
                                                .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    }
                                })
                        })
                        .inner;

                    let term_rect = scroll_out.inner_rect;
                    let pos_to_term = |p: egui::Pos2, term: &TerminalBuffer| -> TermPos {
                        let rel_row = ((p.y - first_row_top) / row_height).floor() as isize;
                        let row = (visible_start as isize + rel_row)
                            .clamp(0, (total_rows - 1) as isize)
                            as usize;
                        let col = ((p.x - content_left).max(0.0) / char_width).round() as usize;
                        TermPos {
                            row,
                            col: col.min(term.row_len(row)),
                        }
                    };

                    let term_interact =
                        ui.interact(term_rect, terminal_id, egui::Sense::click_and_drag());
                    if term_interact.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::Text);
                    }

                    if term_interact.triple_clicked() {
                        if let Some(ptr) = term_interact.interact_pointer_pos() {
                            let p = pos_to_term(ptr, &self.terminal);
                            self.terminal.select_line(p.row);
                            self.drag_anchor = None;
                            ctx.memory_mut(|m| m.request_focus(terminal_id));
                            self.terminal_focused = true;
                        }
                    } else if term_interact.double_clicked() {
                        if let Some(ptr) = term_interact.interact_pointer_pos() {
                            let p = pos_to_term(ptr, &self.terminal);
                            self.terminal.select_word_at(p);
                            self.drag_anchor = None;
                            ctx.memory_mut(|m| m.request_focus(terminal_id));
                            self.terminal_focused = true;
                        }
                    } else if term_interact.drag_started_by(egui::PointerButton::Primary) {
                        if let Some(ptr) = term_interact.interact_pointer_pos() {
                            let p = pos_to_term(ptr, &self.terminal);
                            self.drag_anchor = Some(p);
                            self.terminal.set_selection(p, p);
                            ctx.memory_mut(|m| m.request_focus(terminal_id));
                            self.terminal_focused = true;
                        }
                    } else if term_interact.dragged_by(egui::PointerButton::Primary) {
                        if let (Some(anchor), Some(ptr)) =
                            (self.drag_anchor, term_interact.interact_pointer_pos())
                        {
                            let head = pos_to_term(ptr, &self.terminal);
                            self.terminal.set_selection(anchor, head);
                        }
                    } else if term_interact.clicked() {
                        self.terminal.clear_selection();
                        ctx.memory_mut(|m| m.request_focus(terminal_id));
                        self.terminal_focused = true;
                    }

                    if term_interact.drag_stopped() {
                        self.drag_anchor = None;
                    }

                    if term_interact.clicked_by(egui::PointerButton::Middle) {
                        self.request_terminal_paste(ctx, terminal_id);
                    }

                    term_interact.context_menu(|ui| {
                        let has_sel = self.terminal.has_selection();
                        if ui
                            .add_enabled(has_sel, egui::Button::new("Copy (Ctrl+Shift+C)"))
                            .clicked()
                        {
                            self.copy_terminal_to_clipboard(ctx, false);
                            ui.close_menu();
                        }
                        if ui.button("Paste (Ctrl+V / Shift+Insert)").clicked() {
                            self.request_terminal_paste(ctx, terminal_id);
                            ui.close_menu();
                        }
                        if ui.button("Select All (Ctrl+Shift+A)").clicked() {
                            self.terminal.select_all();
                            ui.close_menu();
                        }
                        if ui.button("Copy All").clicked() {
                            self.copy_terminal_to_clipboard(ctx, true);
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui.button("Clear Terminal").clicked() {
                            self.terminal.clear();
                            ui.close_menu();
                        }
                    });

                    let events = ctx.input(|i| i.events.clone());
                    let mods = ctx.input(|i| i.modifiers);
                    let mut paste_consumed = false;

                    if self.pending_paste {
                        for ev in &events {
                            if let egui::Event::Paste(text) = ev {
                                self.pending_paste = false;
                                paste_consumed = true;
                                let bytes = normalize_paste_bytes(text, self.line_ending);
                                if let Err(e) = self.send_raw_bytes(&bytes) {
                                    self.status_message = format!("Not connected: {e}");
                                }
                                break;
                            }
                        }
                    }

                    if self.terminal_focused {
                        ctx.memory_mut(|m| {
                            m.set_focus_lock_filter(
                                terminal_id,
                                egui::EventFilter {
                                    tab: true,
                                    horizontal_arrows: true,
                                    vertical_arrows: true,
                                    escape: true,
                                },
                            );
                        });
                        for ev in &events {
                            if paste_consumed && matches!(ev, egui::Event::Paste(_)) {
                                continue;
                            }
                            match encode_terminal_event(ev, mods, self.line_ending) {
                                TerminalInputAction::SendBytes(bytes) => {
                                    if let Err(e) = self.send_raw_bytes(&bytes) {
                                        self.status_message = format!("Not connected: {e}");
                                    }
                                }
                                TerminalInputAction::CopyToClipboard => {
                                    self.copy_terminal_to_clipboard(ctx, false);
                                }
                                TerminalInputAction::RequestPaste => {
                                    self.request_terminal_paste(ctx, terminal_id);
                                }
                                TerminalInputAction::SelectAll => {
                                    self.terminal.select_all();
                                }
                                TerminalInputAction::None => {}
                            }
                        }
                    }
                }
                ViewMode::PacketLog => {
                    // Display format and filter
                    ui.horizontal(|ui| {
                        ui.label("Display:");
                        ui.radio_value(&mut self.display_format, DisplayFormat::Raw, "Raw");
                        ui.radio_value(&mut self.display_format, DisplayFormat::Hex, "Hex");
                        ui.radio_value(&mut self.display_format, DisplayFormat::Ascii, "ASCII");

                        ui.separator();
                        ui.label("Filter:");
                        ui.text_edit_singleline(&mut self.filter_text);
                        if ui.button("Clear").clicked() {
                            self.logs.clear();
                        }
                    });

                    ui.separator();

                    // Log viewer (selectable for easy copy)
                    egui::ScrollArea::vertical()
                        .id_salt("packet_log_scroll")
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.style_mut().interaction.selectable_labels = true;
                            let logs = self.filtered_logs();
                            for log in logs {
                                ui.label(&log);
                            }
                        });
                }
            }
        });
    }
}

impl Drop for SerialBrokerApp {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl eframe::App for SerialBrokerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request repaint at target FPS
        ctx.request_repaint_after(frame_interval(self.target_fps));

        if let Some(ref handle) = self.handle {
            self.stats = handle.stats_snapshot();
        }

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
                        self.terminal.push_bytes(&payload);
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
                    BrokerEvent::VirtualPortAdded { id } => {
                        self.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("Virtual port active: {}", id),
                            payload: None,
                        });
                    }
                    BrokerEvent::VirtualPortRemoved { id } => {
                        self.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("Virtual port removed: {}", id),
                            payload: None,
                        });
                    }
                    BrokerEvent::BackpressureDropped {
                        client_id,
                        dropped_count,
                        policy,
                    } => {
                        self.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!(
                                "Backpressure dropped {} event(s) (client={:?}, policy={:?})",
                                dropped_count, client_id, policy
                            ),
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
            .with_app_id("serialbroker")
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    // Run the app
    eframe::run_native(
        "SerialBroker",
        native_options,
        Box::new(move |_cc| {
            let app = SerialBrokerApp::new_live(cli.fps, cli.mock)?;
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

        // Run egui context across both Terminal and PacketLog modes - should not panic
        let ctx = egui::Context::default();
        app.terminal.push_bytes(b"SerialBroker console ready\r\n> ");
        app.view_mode = ViewMode::Terminal;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.render_ui(ctx);
        });
        app.view_mode = ViewMode::PacketLog;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.render_ui(ctx);
        });

        // If we get here without panicking, the test passes
    }

    #[test]
    fn test_live_mock_connect_tx_rx_and_disconnect() {
        let mut app = SerialBrokerApp::new_live(60, true).expect("new_live mock");
        app.connect().expect("connect mock");
        assert_eq!(app.connection_state, ConnectionState::Connected);

        let sent = app.send_raw_bytes(b"HELLO\r").expect("send_raw_bytes");
        assert_eq!(sent, b"HELLO\r".len());

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut saw_echo = false;
        while std::time::Instant::now() < deadline && !saw_echo {
            if let Some(ref mut sub) = app.subscriber {
                while let Some(ev) = sub.try_recv() {
                    if let BrokerEvent::RxData { payload, .. } = ev {
                        app.terminal.push_bytes(&payload);
                        if payload.as_ref() == b"HELLO\r" {
                            saw_echo = true;
                            break;
                        }
                    }
                }
            }
            if !saw_echo {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(saw_echo, "expected echoed HELLO\\r RxData event");
        assert!(app.terminal.plain_text().contains("HELLO"));

        if let Some(ref handle) = app.handle {
            let stats = handle.stats_snapshot();
            assert!(stats.rx_bytes >= 6);
            assert!(stats.tx_bytes >= 6);
        } else {
            panic!("expected active handle");
        }

        app.disconnect();
        assert_eq!(app.connection_state, ConnectionState::Disconnected);
        assert!(app.handle.is_none());
    }

    #[test]
    fn test_live_virtual_port_bind_and_remove() {
        let mut app = SerialBrokerApp::new_live(60, true).expect("new_live mock");
        app.connect().expect("connect mock");

        let spec = VirtualPortSpec {
            id: "vport-live".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 0 },
            read_only: false,
        };
        let label = app
            .add_live_virtual_port(spec, None)
            .expect("add_live_virtual_port");
        assert!(label.starts_with("127.0.0.1:"), "unexpected label: {label}");
        assert_eq!(app.virtual_ports.len(), 1);
        assert_eq!(app.ipc_servers.len(), 1);

        assert!(app.remove_live_virtual_port("vport-live"));
        assert!(app.virtual_ports.is_empty());
        assert!(app.ipc_servers.is_empty());

        app.disconnect();
    }
}
