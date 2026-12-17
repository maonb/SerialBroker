//! Core engine, frozen v1.0 contract, and transport/platform abstractions for SerialBroker.

pub mod engine;
pub mod framing;
pub mod platform;
pub mod protocol;
pub mod transport;

pub use engine::{BrokerEngine, BrokerHandle, BrokerSubscriber, ReconnectPolicy};
pub use framing::{FrameDecoder, DEFAULT_MAX_FRAME_BYTES};
pub use platform::{default_cache_dir, is_process_alive, LockMetadata, SessionGuard};
pub use protocol::{
    BrokerCommand, BrokerError, BrokerEvent, BrokerStats, BufferPolicy, ClientId, ConnectionState,
    DataBits, DropPolicy, ErrorCode, FlowControl, FramingMode, Parity, PortConfig, StopBits,
    VirtualPortId, VirtualPortKind, VirtualPortSpec, CONTRACT_VERSION,
};
pub use transport::{
    list_available_ports, DiscoveredPort, MockFault, MockSerialConfig, MockSerialDriver,
    MockSerialHandle, SerialTransport, TokioSerialTransport,
};
