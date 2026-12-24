//! Serial transport trait and implementations (isolated from core business logic).

pub mod ipc;
pub mod mock;
pub mod pty;
pub mod rfc2217;
pub mod scanner;
pub mod serial;

use async_trait::async_trait;

use crate::protocol::BrokerError;

pub use ipc::{BoundEndpoint, IpcAuthPolicy, IpcServer};
pub use mock::{MockFault, MockSerialConfig, MockSerialDriver, MockSerialHandle};
pub use scanner::{classify_usb_adapter, scan_os_ports, ScannedPort};
pub use serial::{list_available_ports, DiscoveredPort, TokioSerialTransport};

/// Abstract async serial transport implemented by real hardware and `MockSerialDriver`.
#[async_trait]
pub trait SerialTransport: Send + Sync {
    /// Logical or OS device name of the underlying serial port.
    fn port_name(&self) -> &str;

    /// Configured baud rate in bits per second.
    fn baud_rate(&self) -> u32;

    /// Whether the transport currently reports an active connection.
    fn is_connected(&self) -> bool;

    /// Read the next chunk of received bytes into `buf`, returning bytes read.
    async fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, BrokerError>;

    /// Write all bytes from `data` to the transport, returning bytes written.
    async fn write_all(&mut self, data: &[u8]) -> Result<usize, BrokerError>;

    /// Flush any pending outbound bytes.
    async fn flush(&mut self) -> Result<(), BrokerError>;

    /// Attempt to recover from a disconnect or fault state.
    async fn reconnect(&mut self) -> Result<(), BrokerError>;

    /// Cleanly close the transport.
    async fn close(&mut self) -> Result<(), BrokerError>;

    /// Update the serial baud rate at runtime.
    async fn set_baud_rate(&mut self, _baud_rate: u32) -> Result<(), BrokerError> {
        Err(BrokerError::Unsupported(
            "set_baud_rate not supported by transport".to_string(),
        ))
    }

    /// Set the DTR (Data Terminal Ready) control line level.
    async fn set_dtr(&mut self, _level: bool) -> Result<(), BrokerError> {
        Err(BrokerError::Unsupported(
            "set_dtr not supported by transport".to_string(),
        ))
    }

    /// Set the RTS (Request To Send) control line level.
    async fn set_rts(&mut self, _level: bool) -> Result<(), BrokerError> {
        Err(BrokerError::Unsupported(
            "set_rts not supported by transport".to_string(),
        ))
    }

    /// Purge hardware RX and/or TX buffers.
    async fn purge(&mut self, _rx: bool, _tx: bool) -> Result<(), BrokerError> {
        Ok(())
    }
}
