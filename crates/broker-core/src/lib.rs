//! Core engine, frozen v1.0 contract, and transport/platform abstractions for SerialBroker.

pub mod platform;
pub mod protocol;
pub mod transport;

pub use protocol::{
    BrokerCommand, BrokerError, BrokerEvent, BrokerStats, BufferPolicy, ClientId, ConnectionState,
    DataBits, DropPolicy, ErrorCode, FlowControl, FramingMode, Parity, PortConfig, StopBits,
    VirtualPortId, VirtualPortKind, VirtualPortSpec, CONTRACT_VERSION,
};
pub use transport::SerialTransport;
