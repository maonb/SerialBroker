//! Serial transport implementation backed by `tokio-serial` for real hardware ports.

use std::io;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_serial::{
    ClearBuffer, DataBits as SerialDataBits, FlowControl as SerialFlowControl,
    Parity as SerialParity, SerialPort, SerialPortBuilderExt, SerialStream,
    StopBits as SerialStopBits,
};

use crate::protocol::{BrokerError, DataBits, FlowControl, Parity, PortConfig, StopBits};

use super::SerialTransport;

// ---------------------------------------------------------------------------
// DiscoveredPort & list_available_ports
// ---------------------------------------------------------------------------

/// A serial port discovered on the host system.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiscoveredPort {
    pub port_name: String,
    pub description: String,
}

/// Enumerate all serial ports available on the host system.
pub fn list_available_ports() -> Result<Vec<DiscoveredPort>, BrokerError> {
    let ports = tokio_serial::available_ports().map_err(|e| match e.kind() {
        tokio_serial::ErrorKind::Io(io::ErrorKind::NotFound) => {
            BrokerError::PortNotFound(e.to_string())
        }
        _ => BrokerError::Io(e.into()),
    })?;

    let discovered = ports
        .into_iter()
        .map(|info| {
            let description = describe_port_type(&info.port_type);
            DiscoveredPort {
                port_name: info.port_name,
                description,
            }
        })
        .collect();

    Ok(discovered)
}

fn describe_port_type(port_type: &tokio_serial::SerialPortType) -> String {
    match port_type {
        tokio_serial::SerialPortType::UsbPort(usb) => {
            let manufacturer = usb.manufacturer.as_deref().unwrap_or("Unknown");
            let product = usb.product.as_deref().unwrap_or("Unknown");
            format!(
                "USB {manufacturer} {product} ({vid:04x}:{pid:04x})",
                vid = usb.vid,
                pid = usb.pid,
            )
        }
        tokio_serial::SerialPortType::BluetoothPort => "Bluetooth".to_string(),
        tokio_serial::SerialPortType::PciPort => "PCI".to_string(),
        tokio_serial::SerialPortType::Unknown => "Unknown".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Mapping helpers: protocol enums -> tokio_serial enums
// ---------------------------------------------------------------------------

fn map_data_bits(bits: DataBits) -> SerialDataBits {
    match bits {
        DataBits::Five => SerialDataBits::Five,
        DataBits::Six => SerialDataBits::Six,
        DataBits::Seven => SerialDataBits::Seven,
        DataBits::Eight => SerialDataBits::Eight,
    }
}

fn map_parity(parity: Parity) -> SerialParity {
    match parity {
        Parity::None => SerialParity::None,
        Parity::Odd => SerialParity::Odd,
        Parity::Even => SerialParity::Even,
    }
}

fn map_stop_bits(stop_bits: StopBits) -> SerialStopBits {
    match stop_bits {
        StopBits::One => SerialStopBits::One,
        StopBits::Two => SerialStopBits::Two,
    }
}

fn map_flow_control(flow: FlowControl) -> SerialFlowControl {
    match flow {
        FlowControl::None => SerialFlowControl::None,
        FlowControl::Software => SerialFlowControl::Software,
        FlowControl::Hardware => SerialFlowControl::Hardware,
    }
}

// ---------------------------------------------------------------------------
// Error classification helpers
// ---------------------------------------------------------------------------

fn is_disconnect_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::NotConnected
    )
}

fn classify_open_error(err: tokio_serial::Error) -> BrokerError {
    match err.kind() {
        tokio_serial::ErrorKind::Io(io::ErrorKind::PermissionDenied) => {
            BrokerError::PermissionDenied(err.to_string())
        }
        tokio_serial::ErrorKind::Io(io::ErrorKind::NotFound)
        | tokio_serial::ErrorKind::NoDevice => BrokerError::PortNotFound(err.to_string()),
        _ => BrokerError::Transport(err.to_string()),
    }
}

// ---------------------------------------------------------------------------
// TokioSerialTransport
// ---------------------------------------------------------------------------

/// Real hardware serial transport backed by `tokio-serial`.
#[derive(Debug)]
pub struct TokioSerialTransport {
    config: PortConfig,
    stream: Option<SerialStream>,
}

impl TokioSerialTransport {
    /// Open a serial port described by `config`.
    pub fn open(config: PortConfig) -> Result<Self, BrokerError> {
        config.validate()?;

        let port = tokio_serial::new(&config.port_name, config.baud_rate)
            .data_bits(map_data_bits(config.data_bits))
            .parity(map_parity(config.parity))
            .stop_bits(map_stop_bits(config.stop_bits))
            .flow_control(map_flow_control(config.flow_control))
            .open_native_async()
            .map_err(classify_open_error)?;

        Ok(Self {
            config,
            stream: Some(port),
        })
    }
}

#[async_trait]
impl SerialTransport for TokioSerialTransport {
    fn port_name(&self) -> &str {
        &self.config.port_name
    }

    fn baud_rate(&self) -> u32 {
        self.config.baud_rate
    }

    fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    async fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, BrokerError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;

        match stream.read(buf).await {
            Ok(0) => {
                self.stream = None;
                Err(BrokerError::Disconnected(
                    "remote closed connection".to_string(),
                ))
            }
            Ok(n) => Ok(n),
            Err(ref e) if is_disconnect_error(e) => {
                self.stream = None;
                Err(BrokerError::Disconnected(e.to_string()))
            }
            Err(e) => Err(BrokerError::Io(e)),
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<usize, BrokerError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;

        match stream.write_all(data).await {
            Ok(()) => Ok(data.len()),
            Err(ref e) if is_disconnect_error(e) => {
                self.stream = None;
                Err(BrokerError::Disconnected(e.to_string()))
            }
            Err(e) => Err(BrokerError::Io(e)),
        }
    }

    async fn flush(&mut self) -> Result<(), BrokerError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;

        stream.flush().await.map_err(BrokerError::Io)
    }

    async fn reconnect(&mut self) -> Result<(), BrokerError> {
        // Close existing stream (drop it).
        self.stream = None;

        // Re-open using stored config.
        let config = self.config.clone();
        let new_self = Self::open(config)?;
        self.stream = new_self.stream;
        Ok(())
    }

    async fn close(&mut self) -> Result<(), BrokerError> {
        self.stream = None;
        Ok(())
    }

    async fn set_baud_rate(&mut self, baud_rate: u32) -> Result<(), BrokerError> {
        if baud_rate == 0 {
            return Err(BrokerError::InvalidConfig(
                "baud_rate must be greater than 0".to_string(),
            ));
        }
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;
        stream
            .set_baud_rate(baud_rate)
            .map_err(|e| BrokerError::Transport(format!("set_baud_rate({baud_rate}): {e}")))?;
        self.config.baud_rate = baud_rate;
        Ok(())
    }

    async fn set_dtr(&mut self, level: bool) -> Result<(), BrokerError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;
        stream
            .write_data_terminal_ready(level)
            .map_err(|e| BrokerError::Transport(format!("set_dtr({level}): {e}")))?;
        Ok(())
    }

    async fn set_rts(&mut self, level: bool) -> Result<(), BrokerError> {
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;
        stream
            .write_request_to_send(level)
            .map_err(|e| BrokerError::Transport(format!("set_rts({level}): {e}")))?;
        Ok(())
    }

    async fn purge(&mut self, rx: bool, tx: bool) -> Result<(), BrokerError> {
        let target = match (rx, tx) {
            (true, true) => ClearBuffer::All,
            (true, false) => ClearBuffer::Input,
            (false, true) => ClearBuffer::Output,
            (false, false) => return Ok(()),
        };
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| BrokerError::Disconnected("no active stream".to_string()))?;
        stream
            .clear(target)
            .map_err(|e| BrokerError::Transport(format!("purge(rx={rx}, tx={tx}): {e}")))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BufferPolicy, ErrorCode, FramingMode};

    // -- PortConfig validation rejection on open ----------------------------

    #[test]
    fn open_rejects_empty_port_name() {
        let cfg = PortConfig {
            port_name: "  ".to_string(),
            ..PortConfig::default()
        };
        let result = TokioSerialTransport::open(cfg);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn open_rejects_zero_baud() {
        let cfg = PortConfig {
            baud_rate: 0,
            ..PortConfig::default()
        };
        let result = TokioSerialTransport::open(cfg);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code(), ErrorCode::InvalidConfig);
    }

    // -- Mapping helper tests -----------------------------------------------

    #[test]
    fn map_data_bits_covers_all_variants() {
        assert_eq!(map_data_bits(DataBits::Five), SerialDataBits::Five);
        assert_eq!(map_data_bits(DataBits::Six), SerialDataBits::Six);
        assert_eq!(map_data_bits(DataBits::Seven), SerialDataBits::Seven);
        assert_eq!(map_data_bits(DataBits::Eight), SerialDataBits::Eight);
    }

    #[test]
    fn map_parity_covers_all_variants() {
        assert_eq!(map_parity(Parity::None), SerialParity::None);
        assert_eq!(map_parity(Parity::Odd), SerialParity::Odd);
        assert_eq!(map_parity(Parity::Even), SerialParity::Even);
    }

    #[test]
    fn map_stop_bits_covers_all_variants() {
        assert_eq!(map_stop_bits(StopBits::One), SerialStopBits::One);
        assert_eq!(map_stop_bits(StopBits::Two), SerialStopBits::Two);
    }

    #[test]
    fn map_flow_control_covers_all_variants() {
        assert_eq!(map_flow_control(FlowControl::None), SerialFlowControl::None);
        assert_eq!(
            map_flow_control(FlowControl::Software),
            SerialFlowControl::Software
        );
        assert_eq!(
            map_flow_control(FlowControl::Hardware),
            SerialFlowControl::Hardware
        );
    }

    // -- open on nonexistent port returns appropriate error -----------------

    #[tokio::test]
    async fn open_nonexistent_port_returns_error_not_panic() {
        let cfg = PortConfig {
            port_name: "/dev/ttyNONEXISTENT_PORT_9999".to_string(),
            baud_rate: 9600,
            data_bits: DataBits::Eight,
            parity: Parity::None,
            stop_bits: StopBits::One,
            flow_control: FlowControl::None,
            framing: FramingMode::Raw,
            buffers: BufferPolicy::default(),
        };

        let result = TokioSerialTransport::open(cfg);
        assert!(result.is_err(), "expected error for nonexistent port");

        let err = result.unwrap_err();
        let code = err.code();
        assert!(
            matches!(
                code,
                ErrorCode::PortNotFound | ErrorCode::Transport | ErrorCode::Io
            ),
            "unexpected error code: {code:?} (message: {err})"
        );
    }

    // -- DiscoveredPort serialization round-trip ----------------------------

    #[test]
    fn discovered_port_serde_roundtrip() {
        let port = DiscoveredPort {
            port_name: "/dev/ttyUSB0".to_string(),
            description: "USB FTDI Device (0403:6001)".to_string(),
        };
        let json = serde_json::to_string(&port).expect("serialize");
        let back: DiscoveredPort = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(port, back);
    }

    // -- is_disconnect_error classification ---------------------------------

    #[test]
    fn is_disconnect_error_classifies_correctly() {
        assert!(is_disconnect_error(&io::Error::new(
            io::ErrorKind::BrokenPipe,
            "broken"
        )));
        assert!(is_disconnect_error(&io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "eof"
        )));
        assert!(is_disconnect_error(&io::Error::new(
            io::ErrorKind::NotConnected,
            "not connected"
        )));
        assert!(!is_disconnect_error(&io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied"
        )));
    }

    // -- classify_open_error ------------------------------------------------

    #[test]
    fn classify_open_error_maps_kinds() {
        let perm = classify_open_error(
            io::Error::new(io::ErrorKind::PermissionDenied, "no access").into(),
        );
        assert_eq!(perm.code(), ErrorCode::PermissionDenied);

        let not_found =
            classify_open_error(io::Error::new(io::ErrorKind::NotFound, "missing").into());
        assert_eq!(not_found.code(), ErrorCode::PortNotFound);

        let other = classify_open_error(io::Error::other("something else").into());
        assert_eq!(other.code(), ErrorCode::Transport);
    }
}
