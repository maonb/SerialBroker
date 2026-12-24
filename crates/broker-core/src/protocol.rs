//! Frozen v1.0 contract between `broker-core` and all frontends (`broker-cli`, `broker-tui`, `broker-gui`).

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Frozen v1.0 contract semantic version.
pub const CONTRACT_VERSION: &str = "1.0.0";

/// Unique identifier for a connected client/consumer.
pub type ClientId = u64;

/// Unique identifier for a runtime virtual port endpoint.
pub type VirtualPortId = String;

/// UART data bits configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DataBits {
    Five,
    Six,
    Seven,
    #[default]
    Eight,
}

/// UART parity configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Parity {
    #[default]
    None,
    Odd,
    Even,
}

/// UART stop bits configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StopBits {
    #[default]
    One,
    Two,
}

/// UART flow control configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FlowControl {
    #[default]
    None,
    Software,
    Hardware,
}

/// Supported wire framing modes (explicitly excludes full protocol analyzer features in v1.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FramingMode {
    #[default]
    Raw,
    Line {
        delimiter: u8,
    },
    Cobs,
    LengthPrefix {
        header_bytes: u8,
    },
}

/// Explicit drop policy for bounded hot-path channels and ring buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DropPolicy {
    #[default]
    DropOldest,
    DropNewest,
}

/// Bounded capacity settings for RX fan-out, TX arbitration, and read chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferPolicy {
    pub rx_broadcast_capacity: usize,
    pub tx_queue_capacity: usize,
    pub max_chunk_bytes: usize,
    pub drop_policy: DropPolicy,
}

impl Default for BufferPolicy {
    fn default() -> Self {
        Self {
            rx_broadcast_capacity: 1024,
            tx_queue_capacity: 256,
            max_chunk_bytes: 4096,
            drop_policy: DropPolicy::DropOldest,
        }
    }
}

impl BufferPolicy {
    /// Validate that all buffer capacities are strictly bounded and non-zero.
    pub fn validate(&self) -> Result<(), BrokerError> {
        if self.rx_broadcast_capacity == 0 {
            return Err(BrokerError::InvalidConfig(
                "rx_broadcast_capacity must be greater than 0".to_string(),
            ));
        }
        if self.tx_queue_capacity == 0 {
            return Err(BrokerError::InvalidConfig(
                "tx_queue_capacity must be greater than 0".to_string(),
            ));
        }
        if self.max_chunk_bytes == 0 || self.max_chunk_bytes > 65_536 {
            return Err(BrokerError::InvalidConfig(
                "max_chunk_bytes must be within 1..=65536".to_string(),
            ));
        }
        Ok(())
    }
}

/// Physical or mock serial port configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortConfig {
    pub port_name: String,
    pub baud_rate: u32,
    pub data_bits: DataBits,
    pub parity: Parity,
    pub stop_bits: StopBits,
    pub flow_control: FlowControl,
    pub framing: FramingMode,
    pub buffers: BufferPolicy,
}

impl Default for PortConfig {
    fn default() -> Self {
        Self {
            port_name: "/dev/ttyUSB0".to_string(),
            baud_rate: 115_200,
            data_bits: DataBits::Eight,
            parity: Parity::None,
            stop_bits: StopBits::One,
            flow_control: FlowControl::None,
            framing: FramingMode::Raw,
            buffers: BufferPolicy::default(),
        }
    }
}

impl PortConfig {
    /// Validate port configuration, framing parameters, and bounded buffer policy.
    pub fn validate(&self) -> Result<(), BrokerError> {
        if self.port_name.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "port_name cannot be empty".to_string(),
            ));
        }
        if self.baud_rate == 0 {
            return Err(BrokerError::InvalidConfig(
                "baud_rate must be greater than 0".to_string(),
            ));
        }
        if let FramingMode::LengthPrefix { header_bytes } = self.framing {
            if !matches!(header_bytes, 1 | 2 | 4) {
                return Err(BrokerError::InvalidConfig(format!(
                    "LengthPrefix header_bytes must be 1, 2, or 4 (got {header_bytes})"
                )));
            }
        }
        self.buffers.validate()
    }
}

/// Local-only virtual port endpoint types (never binds `0.0.0.0` or remote hosts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VirtualPortKind {
    UnixPty { symlink_path: Option<String> },
    UnixSocket { path: String },
    TcpLoopback { port: u16 },
    Rfc2217 { port: u16 },
    NamedPipe { name: String },
}

/// Specification for registering a virtual consumer endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualPortSpec {
    pub id: VirtualPortId,
    pub kind: VirtualPortKind,
    pub read_only: bool,
}

/// Connection lifecycle state of the underlying serial transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
}

/// Runtime telemetry snapshot emitted by `broker-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BrokerStats {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub dropped_rx_events: u64,
    pub dropped_tx_requests: u64,
    pub active_readers: usize,
    pub reconnect_count: u64,
}

/// Commands sent from frontends (CLI, TUI, GUI) to `broker-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrokerCommand {
    Connect(PortConfig),
    Disconnect,
    Write {
        client_id: ClientId,
        payload: Bytes,
    },
    SetBaudRate {
        client_id: ClientId,
        request_id: u64,
        baud_rate: u32,
    },
    SetControlLines {
        client_id: ClientId,
        request_id: u64,
        dtr: Option<bool>,
        rts: Option<bool>,
    },
    Purge {
        client_id: ClientId,
        request_id: u64,
        rx: bool,
        tx: bool,
    },
    AddVirtualPort(VirtualPortSpec),
    RemoveVirtualPort {
        id: VirtualPortId,
    },
    SetFraming(FramingMode),
    QueryStatus,
    Shutdown,
}

/// Events emitted from `broker-core` to subscribed frontends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrokerEvent {
    StateChanged(ConnectionState),
    RxData {
        seq: u64,
        timestamp_us: u64,
        payload: Bytes,
    },
    TxData {
        client_id: ClientId,
        timestamp_us: u64,
        payload: Bytes,
    },
    TxAck {
        client_id: ClientId,
        bytes_written: usize,
    },
    ControlAck {
        client_id: ClientId,
        request_id: u64,
        baud_rate: u32,
        dtr: Option<bool>,
        rts: Option<bool>,
        ok: bool,
    },
    VirtualPortAdded {
        id: VirtualPortId,
    },
    VirtualPortRemoved {
        id: VirtualPortId,
    },
    BackpressureDropped {
        client_id: Option<ClientId>,
        dropped_count: u64,
        policy: DropPolicy,
    },
    StatusSnapshot {
        state: ConnectionState,
        stats: BrokerStats,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

/// Stable machine-readable error classification for v1.0 frontends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    InvalidConfig,
    Disconnected,
    BackpressureFull,
    PermissionDenied,
    PortNotFound,
    Io,
    Transport,
    Unsupported,
}

/// Typed core error taxonomy.
#[derive(Debug, Error)]
pub enum BrokerError {
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("transport is disconnected: {0}")]
    Disconnected(String),
    #[error("bounded buffer full: {0}")]
    BackpressureFull(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("port not found: {0}")]
    PortNotFound(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("unsupported operation: {0}")]
    Unsupported(String),
}

impl BrokerError {
    /// Map a `BrokerError` into its stable `ErrorCode`.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidConfig(_) => ErrorCode::InvalidConfig,
            Self::Disconnected(_) => ErrorCode::Disconnected,
            Self::BackpressureFull(_) => ErrorCode::BackpressureFull,
            Self::PermissionDenied(_) => ErrorCode::PermissionDenied,
            Self::PortNotFound(_) => ErrorCode::PortNotFound,
            Self::Io(_) => ErrorCode::Io,
            Self::Transport(_) => ErrorCode::Transport,
            Self::Unsupported(_) => ErrorCode::Unsupported,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_port_config_validates() {
        let cfg = PortConfig::default();
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn invalid_port_configs_are_rejected() {
        let empty_name = PortConfig {
            port_name: "   ".to_string(),
            ..PortConfig::default()
        };
        assert_eq!(
            empty_name.validate().unwrap_err().code(),
            ErrorCode::InvalidConfig
        );

        let zero_baud = PortConfig {
            baud_rate: 0,
            ..PortConfig::default()
        };
        assert_eq!(
            zero_baud.validate().unwrap_err().code(),
            ErrorCode::InvalidConfig
        );

        let bad_framing = PortConfig {
            framing: FramingMode::LengthPrefix { header_bytes: 3 },
            ..PortConfig::default()
        };
        assert_eq!(
            bad_framing.validate().unwrap_err().code(),
            ErrorCode::InvalidConfig
        );

        let zero_rx_cap = PortConfig {
            buffers: BufferPolicy {
                rx_broadcast_capacity: 0,
                ..BufferPolicy::default()
            },
            ..PortConfig::default()
        };
        assert_eq!(
            zero_rx_cap.validate().unwrap_err().code(),
            ErrorCode::InvalidConfig
        );
    }

    #[test]
    fn command_and_event_json_roundtrip() {
        let cmd = BrokerCommand::Write {
            client_id: 42,
            payload: Bytes::from_static(b"AT+VER\r\n"),
        };
        let cmd_json = serde_json::to_string(&cmd).expect("serialize command");
        let cmd_back: BrokerCommand = serde_json::from_str(&cmd_json).expect("deserialize command");
        assert_eq!(cmd, cmd_back);

        let evt = BrokerEvent::RxData {
            seq: 7,
            timestamp_us: 123_456,
            payload: Bytes::from_static(b"OK\r\n"),
        };
        let evt_json = serde_json::to_string(&evt).expect("serialize event");
        let evt_back: BrokerEvent = serde_json::from_str(&evt_json).expect("deserialize event");
        assert_eq!(evt, evt_back);
    }

    #[test]
    fn error_codes_map_consistently() {
        let io_err = BrokerError::from(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "eof"));
        assert_eq!(io_err.code(), ErrorCode::Io);
        assert_eq!(
            BrokerError::BackpressureFull("rx".into()).code(),
            ErrorCode::BackpressureFull
        );
        assert_eq!(
            BrokerError::Disconnected("unplugged".into()).code(),
            ErrorCode::Disconnected
        );
    }
}
