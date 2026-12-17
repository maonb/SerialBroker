//! Core engine, frozen v1.0 contract, diagnostics, and transport/platform abstractions for SerialBroker.

pub mod diagnostics;
pub mod engine;
pub mod framing;
pub mod platform;
pub mod protocol;
pub mod transport;

pub use diagnostics::{
    export_diagnostic_bundle, redact_sensitive_line, run_diagnostics, DiagnosticBundle,
    DiagnosticCheck, DiagnosticReport, DiagnosticSeverity,
};
pub use engine::{BrokerEngine, BrokerHandle, BrokerSubscriber, ReconnectPolicy};
pub use framing::{FrameDecoder, DEFAULT_MAX_FRAME_BYTES};
pub use platform::{
    check_serial_permissions, default_cache_dir, is_process_alive, LockMetadata, SessionGuard,
};
pub use protocol::{
    BrokerCommand, BrokerError, BrokerEvent, BrokerStats, BufferPolicy, ClientId, ConnectionState,
    DataBits, DropPolicy, ErrorCode, FlowControl, FramingMode, Parity, PortConfig, StopBits,
    VirtualPortId, VirtualPortKind, VirtualPortSpec, CONTRACT_VERSION,
};
pub use transport::{
    classify_usb_adapter, list_available_ports, scan_os_ports, BoundEndpoint, DiscoveredPort,
    IpcAuthPolicy, IpcServer, MockFault, MockSerialConfig, MockSerialDriver, MockSerialHandle,
    ScannedPort, SerialTransport, TokioSerialTransport,
};
