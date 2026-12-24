//! Per-connection runtime state (`ConnectionSession`).
//!
//! Encapsulates the broker engine, subscriber, IPC virtual port servers,
//! `SessionGuard`, terminal buffer, and packet logs for a single connection
//! (enabling future multi-tab support without restructuring).

use crate::config::SavedVirtualPort;
use crate::stats::ThroughputTracker;
use crate::terminal::TerminalBuffer;
use broker_core::transport::ipc::IpcServer;
use broker_core::{
    BoundEndpoint, BrokerCommand, BrokerEngine, BrokerError, BrokerEvent, BrokerHandle,
    BrokerStats, BrokerSubscriber, ConnectionState, IpcAuthPolicy, MockSerialConfig,
    MockSerialDriver, MockSerialHandle, PortConfig, ReconnectPolicy, SessionGuard,
    TokioSerialTransport, VirtualPortSpec,
};
use bytes::Bytes;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Global atomic counter for unique mock lockfile paths across parallel tests/instances.
static GUI_LOCK_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Maximum log entries to retain in the GUI packet log.
pub const MAX_GUI_LOG_ENTRIES: usize = 1000;

/// Client ID used for interactive terminal typing, paste, and VT100 query responses.
pub const CLIENT_ID_GUI_TERMINAL: u64 = 0;

/// Client ID used for payloads sent from the bottom Send bar and Auto-Repeat timer.
pub const CLIENT_ID_GUI_SEND_BAR: u64 = 9_999;

/// Display format for payload data in Packet Log view.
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

/// A single log entry in the GUI Packet Log.
#[derive(Debug, Clone)]
pub struct GuiLogEntry {
    #[allow(dead_code)]
    pub seq: u64,
    pub text: String,
    pub payload: Option<Bytes>,
}

/// Runtime status of a saved virtual port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualPortRuntime {
    Inactive,
    Active { endpoint_label: String },
    Suspended,
    Error(String),
}

/// Runtime state for a single serial connection.
pub struct ConnectionSession {
    pub connection_state: ConnectionState,
    pub connected_since: Option<Instant>,
    pub live_baud_rate: Option<u32>,
    pub current_dtr: Option<bool>,
    pub current_rts: Option<bool>,
    pub stats: BrokerStats,
    pub throughput: ThroughputTracker,
    pub terminal: TerminalBuffer,
    pub logs: VecDeque<GuiLogEntry>,
    pub vport_states: HashMap<String, VirtualPortRuntime>,
    pub handle: Option<BrokerHandle>,
    pub subscriber: Option<BrokerSubscriber>,
    pub engine_task: Option<tokio::task::JoinHandle<Result<(), BrokerError>>>,
    pub mock_handle: Option<MockSerialHandle>,
    pub ipc_servers: Vec<IpcServer>,
    pub session_guard: Option<SessionGuard>,
}

impl Default for ConnectionSession {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionSession {
    pub fn new() -> Self {
        Self {
            connection_state: ConnectionState::Disconnected,
            connected_since: None,
            live_baud_rate: None,
            current_dtr: None,
            current_rts: None,
            stats: BrokerStats::default(),
            throughput: ThroughputTracker::new(),
            terminal: TerminalBuffer::new(),
            logs: VecDeque::with_capacity(MAX_GUI_LOG_ENTRIES),
            vport_states: HashMap::new(),
            handle: None,
            subscriber: None,
            engine_task: None,
            mock_handle: None,
            ipc_servers: Vec::new(),
            session_guard: None,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.handle.is_some()
    }

    pub fn active_vport_count(&self) -> usize {
        self.ipc_servers.len()
    }

    /// Return the live endpoint label for an active `IpcServer`.
    pub fn live_endpoint_label(server: &IpcServer) -> String {
        match server.endpoint() {
            BoundEndpoint::TcpLoopback(addr) => addr.to_string(),
            BoundEndpoint::Rfc2217(addr) => format!("rfc2217://{addr}"),
            BoundEndpoint::UnixSocket(path) => path.display().to_string(),
            BoundEndpoint::UnixPty {
                slave_path,
                symlink_path,
            } => symlink_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| slave_path.display().to_string()),
        }
    }

    /// Single source of truth: if `ipc_servers` holds a live server for `id`,
    /// it is ALWAYS `Active`, preventing false `OFF` flickers in the UI.
    pub fn vport_state(&self, id: &str) -> VirtualPortRuntime {
        if let Some(server) = self.ipc_servers.iter().find(|s| s.spec().id == id) {
            return VirtualPortRuntime::Active {
                endpoint_label: Self::live_endpoint_label(server),
            };
        }
        self.vport_states
            .get(id)
            .cloned()
            .unwrap_or(VirtualPortRuntime::Inactive)
    }

    pub fn is_vport_active(&self, id: &str) -> bool {
        self.ipc_servers.iter().any(|s| s.spec().id == id)
    }

    /// Push a log entry, enforcing `MAX_GUI_LOG_ENTRIES` with DropOldest policy.
    pub fn push_log(&mut self, entry: GuiLogEntry) {
        if self.logs.len() >= MAX_GUI_LOG_ENTRIES {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }

    /// Connect to the configured serial port (or mock loopback driver) and start `BrokerEngine`.
    pub fn connect(
        &mut self,
        rt: &tokio::runtime::Runtime,
        cfg: PortConfig,
        mock_mode: bool,
    ) -> Result<(), BrokerError> {
        if self.handle.is_some() {
            self.disconnect(Some(rt));
        }

        cfg.validate()?;

        let guard = if mock_mode {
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
            let _enter = rt.enter();
            if mock_mode {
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
        self.connection_state = ConnectionState::Connected;
        self.connected_since = Some(Instant::now());
        self.live_baud_rate = Some(cfg.baud_rate);
        self.current_dtr = None;
        self.current_rts = None;
        self.throughput.reset();

        Ok(())
    }

    /// Gracefully shut down active IPC virtual ports, the broker engine, and release `SessionGuard`.
    ///
    /// Active virtual ports transition to `Suspended` rather than being deleted.
    pub fn disconnect(&mut self, rt: Option<&tokio::runtime::Runtime>) {
        let servers = std::mem::take(&mut self.ipc_servers);
        for state in self.vport_states.values_mut() {
            if matches!(state, VirtualPortRuntime::Active { .. }) {
                *state = VirtualPortRuntime::Suspended;
            }
        }

        let handle = self.handle.take();
        let task = self.engine_task.take();

        if let Some(rt) = rt {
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
        self.connected_since = None;
        self.live_baud_rate = None;
        self.current_dtr = None;
        self.current_rts = None;
        self.throughput.reset();
    }

    /// Bind and register a live IPC virtual port against the active broker session.
    pub fn activate_virtual_port(
        &mut self,
        rt: &tokio::runtime::Runtime,
        spec: VirtualPortSpec,
        token: Option<String>,
    ) -> Result<String, BrokerError> {
        if spec.id.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "Virtual port ID cannot be empty".to_string(),
            ));
        }
        if self.is_vport_active(&spec.id) {
            return Err(BrokerError::InvalidConfig(format!(
                "Virtual port ID '{}' is already active",
                spec.id
            )));
        }

        let handle = self.handle.clone().ok_or_else(|| {
            BrokerError::InvalidConfig(
                "Connect to a serial port before activating a virtual port".to_string(),
            )
        })?;

        let server = match rt.block_on(IpcServer::bind(
            spec.clone(),
            handle.clone(),
            IpcAuthPolicy { token },
        )) {
            Ok(s) => s,
            Err(e) => {
                self.vport_states
                    .insert(spec.id.clone(), VirtualPortRuntime::Error(e.to_string()));
                return Err(e);
            }
        };

        let endpoint_label = match server.endpoint() {
            BoundEndpoint::TcpLoopback(addr) => addr.to_string(),
            BoundEndpoint::Rfc2217(addr) => format!("rfc2217://{addr}"),
            BoundEndpoint::UnixSocket(path) => {
                if let Some(ref mut guard) = self.session_guard {
                    let _ = guard.register_resource(path.clone());
                }
                path.display().to_string()
            }
            BoundEndpoint::UnixPty {
                slave_path,
                symlink_path,
            } => {
                if let Some(link) = symlink_path {
                    if let Some(ref mut guard) = self.session_guard {
                        let _ = guard.register_resource(link.clone());
                    }
                    link.display().to_string()
                } else {
                    slave_path.display().to_string()
                }
            }
        };

        if let Err(err) = handle.try_send_command(BrokerCommand::AddVirtualPort(spec.clone())) {
            rt.block_on(server.shutdown());
            self.vport_states
                .insert(spec.id.clone(), VirtualPortRuntime::Error(err.to_string()));
            return Err(err);
        }

        self.vport_states.insert(
            spec.id.clone(),
            VirtualPortRuntime::Active {
                endpoint_label: endpoint_label.clone(),
            },
        );
        self.ipc_servers.push(server);
        Ok(endpoint_label)
    }

    /// Deactivate a live virtual port by ID (keeps its saved definition intact).
    pub fn deactivate_virtual_port(
        &mut self,
        rt: Option<&tokio::runtime::Runtime>,
        id: &str,
    ) -> bool {
        let mut removed = false;
        if let Some(pos) = self.ipc_servers.iter().position(|s| s.spec().id == id) {
            let server = self.ipc_servers.remove(pos);
            if let Some(rt) = rt {
                rt.block_on(server.shutdown());
            }
            removed = true;
            // Only notify the engine when this vport was actually active,
            // avoiding spurious "virtual port '...' not found" engine errors.
            if let Some(ref handle) = self.handle {
                let _ = handle
                    .try_send_command(BrokerCommand::RemoveVirtualPort { id: id.to_string() });
            }
        }
        if let Some(state) = self.vport_states.get_mut(id) {
            if matches!(state, VirtualPortRuntime::Active { .. }) {
                removed = true;
            }
            *state = VirtualPortRuntime::Inactive;
        }
        removed
    }

    /// Activate all saved virtual ports marked `auto_activate` or `was_active`.
    pub fn activate_saved_vports(
        &mut self,
        rt: &tokio::runtime::Runtime,
        saved: &[SavedVirtualPort],
    ) -> Vec<(String, Result<String, BrokerError>)> {
        let mut results = Vec::new();
        for vp in saved {
            if vp.auto_activate || vp.was_active {
                let res = self.activate_virtual_port(rt, vp.to_spec(), vp.token.clone());
                results.push((vp.id.clone(), res));
            }
        }
        results
    }

    /// Send raw bytes directly through the active broker engine as interactive GUI terminal.
    pub fn send_raw_bytes(&mut self, bytes: &[u8], local_echo: bool) -> Result<usize, BrokerError> {
        self.send_raw_bytes_as(CLIENT_ID_GUI_TERMINAL, bytes, local_echo)
    }

    /// Send raw bytes directly through the active broker engine with an explicit `client_id`.
    pub fn send_raw_bytes_as(
        &mut self,
        client_id: u64,
        bytes: &[u8],
        local_echo: bool,
    ) -> Result<usize, BrokerError> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let handle = self
            .handle
            .as_ref()
            .ok_or_else(|| BrokerError::Transport("Not connected".to_string()))?;

        handle.try_send_command(BrokerCommand::Write {
            client_id,
            payload: Bytes::copy_from_slice(bytes),
        })?;
        if local_echo {
            self.terminal.push_local_echo(bytes);
        }
        Ok(bytes.len())
    }

    /// Drain up to `max_events` from the subscriber non-blockingly.
    pub fn drain_events(&mut self, max_events: usize) -> Vec<BrokerEvent> {
        let mut drained = Vec::new();
        if let Some(mut subscriber) = self.subscriber.take() {
            while drained.len() < max_events {
                match subscriber.try_recv() {
                    Some(event) => drained.push(event),
                    None => break,
                }
            }
            self.subscriber = Some(subscriber);
        }
        drained
    }
}
