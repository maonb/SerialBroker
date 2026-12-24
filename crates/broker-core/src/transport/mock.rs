//! Mock serial transport for testing without real hardware.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::sync::{mpsc, Notify};

use crate::protocol::{BrokerError, DropPolicy};

/// Fault injection modes for testing error handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockFault {
    /// No faults injected.
    None,
    /// Disconnect after writing/reading the specified number of bytes.
    DisconnectAfterBytes(usize),
    /// Immediately disconnect on any operation.
    ImmediateDisconnect,
}

/// Configuration for the mock serial driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockSerialConfig {
    /// Logical port name (e.g., "mock0").
    pub port_name: String,
    /// Baud rate in bits per second.
    pub baud_rate: u32,
    /// If true, writes loop back to reads.
    pub loopback: bool,
    /// If true, pace operations according to baud rate.
    pub simulate_baudrate: bool,
    /// If Some(n), corrupt every n-th byte with deterministic noise.
    pub corrupt_every_n_bytes: Option<usize>,
    /// Seed for deterministic noise generation.
    pub noise_seed: u64,
    /// Maximum RX buffer capacity in bytes.
    pub rx_buffer_capacity: usize,
    /// Maximum TX channel capacity in bytes.
    pub tx_channel_capacity: usize,
    /// Maximum chunk size for read/write operations.
    pub max_chunk_bytes: usize,
    /// Policy for handling RX buffer overflow.
    pub drop_policy: DropPolicy,
    /// Fault injection mode.
    pub fault: MockFault,
}

impl Default for MockSerialConfig {
    fn default() -> Self {
        Self {
            port_name: "mock0".into(),
            baud_rate: 115_200,
            loopback: true,
            simulate_baudrate: false,
            corrupt_every_n_bytes: None,
            noise_seed: 0x5EED_CAFE_BABE_1234,
            rx_buffer_capacity: 4096,
            tx_channel_capacity: 256,
            max_chunk_bytes: 4096,
            drop_policy: DropPolicy::DropOldest,
            fault: MockFault::None,
        }
    }
}

/// Shared state between driver and handle for loopback and fault coordination.
struct SharedState {
    connected: AtomicBool,
    dropped_rx_bytes: AtomicU64,
    rx_buffer: Mutex<VecDeque<u8>>,
    rx_notify: Notify,
    disconnect_notify: Notify,
    bytes_processed: AtomicU64,
    fault: MockFault,
    allow_reconnect: AtomicBool,
    baud_rate: AtomicU32,
    dtr: AtomicBool,
    rts: AtomicBool,
}

impl SharedState {
    fn new(config: &MockSerialConfig) -> Self {
        Self {
            connected: AtomicBool::new(true),
            dropped_rx_bytes: AtomicU64::new(0),
            rx_buffer: Mutex::new(VecDeque::with_capacity(config.rx_buffer_capacity)),
            rx_notify: Notify::new(),
            disconnect_notify: Notify::new(),
            bytes_processed: AtomicU64::new(0),
            fault: config.fault,
            allow_reconnect: AtomicBool::new(false),
            baud_rate: AtomicU32::new(config.baud_rate),
            dtr: AtomicBool::new(false),
            rts: AtomicBool::new(false),
        }
    }

    fn check_fault(&self, bytes_to_process: usize) -> Result<(), BrokerError> {
        match self.fault {
            MockFault::None => Ok(()),
            MockFault::ImmediateDisconnect => {
                self.connected.store(false, Ordering::SeqCst);
                Err(BrokerError::Disconnected("immediate disconnect".into()))
            }
            MockFault::DisconnectAfterBytes(limit) => {
                let current = self.bytes_processed.load(Ordering::SeqCst);
                if current + bytes_to_process as u64 >= limit as u64 {
                    self.connected.store(false, Ordering::SeqCst);
                    Err(BrokerError::Disconnected("disconnect after bytes".into()))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn record_bytes(&self, count: usize) {
        self.bytes_processed
            .fetch_add(count as u64, Ordering::SeqCst);
    }
}

/// Mock serial driver implementing `SerialTransport`.
pub struct MockSerialDriver {
    config: MockSerialConfig,
    shared: Arc<SharedState>,
    tx_sender: Option<mpsc::Sender<Bytes>>,
    rng_state: u64,
}

impl MockSerialDriver {
    /// Create a connected driver/handle pair with validated configuration.
    pub fn pair(config: MockSerialConfig) -> Result<(Self, MockSerialHandle), BrokerError> {
        if config.port_name.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "port_name cannot be empty".into(),
            ));
        }
        if config.baud_rate == 0 {
            return Err(BrokerError::InvalidConfig(
                "baud_rate must be greater than 0".into(),
            ));
        }
        if config.rx_buffer_capacity == 0 {
            return Err(BrokerError::InvalidConfig(
                "rx_buffer_capacity must be greater than 0".into(),
            ));
        }
        if config.tx_channel_capacity == 0 {
            return Err(BrokerError::InvalidConfig(
                "tx_channel_capacity must be greater than 0".into(),
            ));
        }
        if config.max_chunk_bytes == 0 {
            return Err(BrokerError::InvalidConfig(
                "max_chunk_bytes must be greater than 0".into(),
            ));
        }

        let shared = Arc::new(SharedState::new(&config));
        let (tx_sender, tx_receiver) = mpsc::channel(config.tx_channel_capacity);

        let driver = Self {
            config: config.clone(),
            shared: Arc::clone(&shared),
            tx_sender: if config.loopback {
                None
            } else {
                Some(tx_sender)
            },
            rng_state: config.noise_seed,
        };

        let handle = MockSerialHandle {
            shared: Arc::clone(&shared),
            rx_receiver: Some(tx_receiver),
            config,
        };

        Ok((driver, handle))
    }

    /// Returns the number of RX bytes dropped due to buffer overflow.
    pub fn dropped_rx_bytes(&self) -> u64 {
        self.shared.dropped_rx_bytes.load(Ordering::SeqCst)
    }

    /// Deterministic xorshift64 RNG for noise generation.
    fn next_rng(&mut self) -> u64 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        x
    }

    /// Apply deterministic bit-flip noise to data if corruption is enabled.
    fn apply_noise(&mut self, data: &mut [u8], offset: usize) {
        if let Some(n) = self.config.corrupt_every_n_bytes {
            if n > 0 {
                for (i, byte) in data.iter_mut().enumerate() {
                    if (offset + i) % n == 0 {
                        let rng_val = self.next_rng();
                        let bit_pos = (rng_val % 8) as u32;
                        *byte ^= 1 << bit_pos;
                    }
                }
            }
        }
    }

    /// Push bytes into the bounded RX buffer according to drop policy.
    fn push_to_rx_buffer(&self, data: &[u8]) {
        let capacity = self.config.rx_buffer_capacity;
        let mut buffer = self
            .shared
            .rx_buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        match self.config.drop_policy {
            DropPolicy::DropOldest => {
                for &byte in data {
                    if buffer.len() >= capacity {
                        buffer.pop_front();
                        self.shared.dropped_rx_bytes.fetch_add(1, Ordering::SeqCst);
                    }
                    buffer.push_back(byte);
                }
            }
            DropPolicy::DropNewest => {
                let remaining = capacity.saturating_sub(buffer.len());
                for (i, &byte) in data.iter().enumerate() {
                    if i < remaining {
                        buffer.push_back(byte);
                    } else {
                        self.shared.dropped_rx_bytes.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }

        self.shared.rx_notify.notify_waiters();
    }

    /// Calculate delay for baud rate simulation.
    fn baud_delay(&self, bytes: usize) -> std::time::Duration {
        if self.config.simulate_baudrate && self.config.baud_rate > 0 {
            let bits = bytes * 10;
            let micros = (bits as u64 * 1_000_000) / self.config.baud_rate as u64;
            std::time::Duration::from_micros(micros)
        } else {
            std::time::Duration::ZERO
        }
    }
}

#[async_trait]
impl crate::transport::SerialTransport for MockSerialDriver {
    fn port_name(&self) -> &str {
        &self.config.port_name
    }

    fn baud_rate(&self) -> u32 {
        self.config.baud_rate
    }

    fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::SeqCst)
    }

    async fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, BrokerError> {
        if buf.is_empty() {
            return Ok(0);
        }

        if !self.is_connected() {
            return Err(BrokerError::Disconnected("transport closed".into()));
        }

        if let MockFault::ImmediateDisconnect = self.shared.fault {
            self.shared.connected.store(false, Ordering::SeqCst);
            return Err(BrokerError::Disconnected("immediate disconnect".into()));
        }

        let max_read = buf.len().min(self.config.max_chunk_bytes);

        loop {
            let notified = self.shared.rx_notify.notified();
            let disconnect_notified = self.shared.disconnect_notify.notified();
            tokio::pin!(notified);
            tokio::pin!(disconnect_notified);
            notified.as_mut().enable();
            disconnect_notified.as_mut().enable();

            if !self.is_connected() {
                return Err(BrokerError::Disconnected("transport closed".into()));
            }
            let count = {
                let mut buffer = self
                    .shared
                    .rx_buffer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if buffer.is_empty() {
                    0
                } else {
                    let read_len = buffer.len().min(max_read);
                    let mut count = 0;
                    for (i, byte) in buffer.iter().take(read_len).enumerate() {
                        buf[i] = *byte;
                        count += 1;
                    }
                    for _ in 0..count {
                        buffer.pop_front();
                    }
                    count
                }
            };

            if count > 0 {
                self.shared.check_fault(count)?;
                self.shared.record_bytes(count);

                let delay = self.baud_delay(count);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }

                return Ok(count);
            }

            tokio::select! {
                _ = &mut notified => continue,
                _ = &mut disconnect_notified => {
                    self.shared.connected.store(false, Ordering::SeqCst);
                    return Err(BrokerError::Disconnected("peer disconnected".into()));
                }
            }
        }
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<usize, BrokerError> {
        if data.is_empty() {
            return Ok(0);
        }

        if !self.is_connected() {
            return Err(BrokerError::Disconnected("transport closed".into()));
        }

        if let MockFault::ImmediateDisconnect = self.shared.fault {
            self.shared.connected.store(false, Ordering::SeqCst);
            return Err(BrokerError::Disconnected("immediate disconnect".into()));
        }

        self.shared.check_fault(data.len())?;

        let mut data_copy = data.to_vec();
        self.apply_noise(&mut data_copy, 0);

        let delay = self.baud_delay(data.len());
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }

        if self.config.loopback {
            self.push_to_rx_buffer(&data_copy);
        } else if let Some(ref sender) = self.tx_sender {
            let mut offset = 0;
            while offset < data_copy.len() {
                let end = (offset + self.config.max_chunk_bytes).min(data_copy.len());
                let chunk = Bytes::copy_from_slice(&data_copy[offset..end]);
                sender.try_send(chunk).map_err(|e| match e {
                    mpsc::error::TrySendError::Full(_) => {
                        BrokerError::BackpressureFull("tx channel full".into())
                    }
                    mpsc::error::TrySendError::Closed(_) => {
                        BrokerError::Disconnected("tx channel closed".into())
                    }
                })?;
                offset = end;
            }
        }

        self.shared.record_bytes(data.len());
        Ok(data.len())
    }

    async fn flush(&mut self) -> Result<(), BrokerError> {
        if !self.is_connected() {
            return Err(BrokerError::Disconnected("transport closed".into()));
        }
        Ok(())
    }

    async fn reconnect(&mut self) -> Result<(), BrokerError> {
        if !self.shared.allow_reconnect.load(Ordering::SeqCst) {
            return Err(BrokerError::Disconnected(
                "reconnect not allowed by peer".into(),
            ));
        }

        self.shared.connected.store(true, Ordering::SeqCst);
        self.shared.bytes_processed.store(0, Ordering::SeqCst);
        self.shared.allow_reconnect.store(false, Ordering::SeqCst);

        {
            let mut buffer = self
                .shared
                .rx_buffer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            buffer.clear();
        }

        Ok(())
    }

    async fn close(&mut self) -> Result<(), BrokerError> {
        self.shared.connected.store(false, Ordering::SeqCst);
        self.shared.disconnect_notify.notify_waiters();

        if let Some(sender) = self.tx_sender.take() {
            drop(sender);
        }

        Ok(())
    }

    async fn set_baud_rate(&mut self, baud_rate: u32) -> Result<(), BrokerError> {
        if baud_rate == 0 {
            return Err(BrokerError::InvalidConfig(
                "baud_rate must be greater than 0".into(),
            ));
        }
        self.config.baud_rate = baud_rate;
        self.shared.baud_rate.store(baud_rate, Ordering::SeqCst);
        Ok(())
    }

    async fn set_dtr(&mut self, level: bool) -> Result<(), BrokerError> {
        self.shared.dtr.store(level, Ordering::SeqCst);
        Ok(())
    }

    async fn set_rts(&mut self, level: bool) -> Result<(), BrokerError> {
        self.shared.rts.store(level, Ordering::SeqCst);
        Ok(())
    }

    async fn purge(&mut self, rx: bool, _tx: bool) -> Result<(), BrokerError> {
        if rx {
            let mut buffer = self
                .shared
                .rx_buffer
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            buffer.clear();
        }
        Ok(())
    }
}

/// Handle for the peer side of a mock serial connection.
pub struct MockSerialHandle {
    shared: Arc<SharedState>,
    rx_receiver: Option<mpsc::Receiver<Bytes>>,
    config: MockSerialConfig,
}

impl MockSerialHandle {
    /// Inject bytes into the RX buffer as if received from the peer.
    pub fn inject_rx(&self, data: &[u8]) -> Result<(), BrokerError> {
        if !self.shared.connected.load(Ordering::SeqCst) {
            return Err(BrokerError::Disconnected("transport closed".into()));
        }

        let capacity = self.config.rx_buffer_capacity;
        let mut buffer = self
            .shared
            .rx_buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        match self.config.drop_policy {
            DropPolicy::DropOldest => {
                for &byte in data {
                    if buffer.len() >= capacity {
                        buffer.pop_front();
                        self.shared.dropped_rx_bytes.fetch_add(1, Ordering::SeqCst);
                    }
                    buffer.push_back(byte);
                }
            }
            DropPolicy::DropNewest => {
                let remaining = capacity.saturating_sub(buffer.len());
                for (i, &byte) in data.iter().enumerate() {
                    if i < remaining {
                        buffer.push_back(byte);
                    } else {
                        self.shared.dropped_rx_bytes.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        }

        self.shared.rx_notify.notify_waiters();
        Ok(())
    }

    /// Receive the next TX chunk from the driver (non-loopback mode).
    pub async fn recv_tx(&mut self) -> Option<Bytes> {
        if let Some(ref mut receiver) = self.rx_receiver {
            receiver.recv().await
        } else {
            None
        }
    }

    /// Current simulated baud rate.
    pub fn baud_rate(&self) -> u32 {
        self.shared.baud_rate.load(Ordering::SeqCst)
    }

    /// Current simulated DTR line state.
    pub fn dtr(&self) -> bool {
        self.shared.dtr.load(Ordering::SeqCst)
    }

    /// Current simulated RTS line state.
    pub fn rts(&self) -> bool {
        self.shared.rts.load(Ordering::SeqCst)
    }

    /// Try to receive a TX chunk without blocking.
    pub fn try_recv_tx(&mut self) -> Option<Bytes> {
        if let Some(ref mut receiver) = self.rx_receiver {
            receiver.try_recv().ok()
        } else {
            None
        }
    }

    /// Trigger a disconnect from the peer side.
    pub fn trigger_disconnect(&self) {
        self.shared.connected.store(false, Ordering::SeqCst);
        self.shared.disconnect_notify.notify_waiters();
    }

    /// Allow the driver to reconnect after a disconnect.
    pub fn allow_reconnect(&self) {
        self.shared.allow_reconnect.store(true, Ordering::SeqCst);
    }

    /// Returns the number of RX bytes dropped due to buffer overflow.
    pub fn dropped_rx_bytes(&self) -> u64 {
        self.shared.dropped_rx_bytes.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::SerialTransport;

    #[tokio::test]
    async fn config_validation_rejects_invalid() {
        let empty_name = MockSerialConfig {
            port_name: "   ".into(),
            ..Default::default()
        };
        let result = MockSerialDriver::pair(empty_name);
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));

        let zero_baud = MockSerialConfig {
            baud_rate: 0,
            ..Default::default()
        };
        let result = MockSerialDriver::pair(zero_baud);
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));

        let zero_rx = MockSerialConfig {
            rx_buffer_capacity: 0,
            ..Default::default()
        };
        let result = MockSerialDriver::pair(zero_rx);
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));

        let zero_tx = MockSerialConfig {
            tx_channel_capacity: 0,
            ..Default::default()
        };
        let result = MockSerialDriver::pair(zero_tx);
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));

        let zero_chunk = MockSerialConfig {
            max_chunk_bytes: 0,
            ..Default::default()
        };
        let result = MockSerialDriver::pair(zero_chunk);
        assert!(matches!(result, Err(BrokerError::InvalidConfig(_))));
    }

    #[tokio::test]
    async fn loopback_roundtrip() {
        let config = MockSerialConfig {
            loopback: true,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        let test_data = b"Hello, Mock!";
        let written = driver.write_all(test_data).await.unwrap();
        assert_eq!(written, test_data.len());

        let mut buf = [0u8; 64];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, test_data.len());
        assert_eq!(&buf[..read], test_data);
    }

    #[tokio::test]
    async fn peer_inject_and_recv() {
        let config = MockSerialConfig {
            loopback: false,
            ..Default::default()
        };
        let (mut driver, mut handle) = MockSerialDriver::pair(config).unwrap();

        let test_data = b"From peer";
        handle.inject_rx(test_data).unwrap();

        let mut buf = [0u8; 64];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, test_data.len());
        assert_eq!(&buf[..read], test_data);

        let tx_data = b"To peer";
        driver.write_all(tx_data).await.unwrap();
        let received = handle.recv_tx().await;
        assert!(received.is_some());
        assert_eq!(&received.unwrap()[..], tx_data);
    }

    #[tokio::test]
    async fn deterministic_noise_corruption() {
        let config = MockSerialConfig {
            loopback: true,
            corrupt_every_n_bytes: Some(2),
            noise_seed: 12345,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        let test_data = b"ABCDE";
        driver.write_all(test_data).await.unwrap();

        let mut buf = [0u8; 64];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, test_data.len());

        let corrupted = &buf[..read];
        assert_ne!(corrupted, test_data);

        let mut driver2 = {
            let config = MockSerialConfig {
                loopback: true,
                corrupt_every_n_bytes: Some(2),
                noise_seed: 12345,
                ..Default::default()
            };
            let (d, _) = MockSerialDriver::pair(config).unwrap();
            d
        };
        driver2.write_all(test_data).await.unwrap();
        let mut buf2 = [0u8; 64];
        driver2.read_chunk(&mut buf2).await.unwrap();
        assert_eq!(&buf2[..read], corrupted);
    }

    #[tokio::test]
    async fn disconnect_after_bytes_and_reconnect() {
        let config = MockSerialConfig {
            loopback: true,
            fault: MockFault::DisconnectAfterBytes(10),
            ..Default::default()
        };
        let (mut driver, handle) = MockSerialDriver::pair(config).unwrap();

        driver.write_all(b"12345").await.unwrap();
        let result = driver.write_all(b"67890").await;
        assert!(matches!(result, Err(BrokerError::Disconnected(_))));

        assert!(!driver.is_connected());

        handle.allow_reconnect();
        driver.reconnect().await.unwrap();
        assert!(driver.is_connected());

        driver.write_all(b"abc").await.unwrap();
    }

    #[tokio::test]
    async fn trigger_disconnect_and_allow_reconnect() {
        let config = MockSerialConfig {
            loopback: true,
            ..Default::default()
        };
        let (mut driver, handle) = MockSerialDriver::pair(config).unwrap();

        driver.write_all(b"test").await.unwrap();
        handle.trigger_disconnect();

        let result = driver.write_all(b"more").await;
        assert!(matches!(result, Err(BrokerError::Disconnected(_))));

        handle.allow_reconnect();
        driver.reconnect().await.unwrap();
        assert!(driver.is_connected());
    }

    #[tokio::test]
    async fn drop_oldest_policy() {
        let config = MockSerialConfig {
            loopback: true,
            rx_buffer_capacity: 4,
            drop_policy: DropPolicy::DropOldest,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        driver.write_all(b"ABCDE").await.unwrap();

        let mut buf = [0u8; 64];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, 4);
        assert_eq!(&buf[..read], b"BCDE");
        assert_eq!(driver.dropped_rx_bytes(), 1);
    }

    #[tokio::test]
    async fn drop_newest_policy() {
        let config = MockSerialConfig {
            loopback: true,
            rx_buffer_capacity: 4,
            drop_policy: DropPolicy::DropNewest,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        driver.write_all(b"ABCDE").await.unwrap();

        let mut buf = [0u8; 64];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, 4);
        assert_eq!(&buf[..read], b"ABCD");
        assert_eq!(driver.dropped_rx_bytes(), 1);
    }

    #[tokio::test]
    async fn backpressure_full_error() {
        let config = MockSerialConfig {
            loopback: false,
            tx_channel_capacity: 2,
            max_chunk_bytes: 1,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        driver.write_all(b"AB").await.unwrap();

        let result = driver.write_all(b"C").await;
        assert!(matches!(result, Err(BrokerError::BackpressureFull(_))));
    }

    #[tokio::test]
    async fn baudrate_pacing() {
        let config = MockSerialConfig {
            loopback: true,
            simulate_baudrate: true,
            baud_rate: 1000,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        let start = std::time::Instant::now();
        driver.write_all(b"test").await.unwrap();
        let elapsed = start.elapsed();

        let expected_micros = ((4 * 10 * 1_000_000) / 1000) as u128;
        assert!(elapsed.as_micros() >= expected_micros / 2);
    }

    #[tokio::test]
    async fn immediate_disconnect_fault() {
        let config = MockSerialConfig {
            fault: MockFault::ImmediateDisconnect,
            ..Default::default()
        };
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        let result = driver.write_all(b"test").await;
        assert!(matches!(result, Err(BrokerError::Disconnected(_))));
        assert!(!driver.is_connected());
    }

    #[tokio::test]
    async fn empty_buffer_read_returns_zero() {
        let config = MockSerialConfig::default();
        let (mut driver, _handle) = MockSerialDriver::pair(config).unwrap();

        let mut buf = [];
        let read = driver.read_chunk(&mut buf).await.unwrap();
        assert_eq!(read, 0);
    }

    #[tokio::test]
    async fn close_and_reconnect() {
        let config = MockSerialConfig {
            loopback: true,
            ..Default::default()
        };
        let (mut driver, handle) = MockSerialDriver::pair(config).unwrap();

        driver.close().await.unwrap();
        assert!(!driver.is_connected());

        let result = driver.write_all(b"test").await;
        assert!(matches!(result, Err(BrokerError::Disconnected(_))));

        handle.allow_reconnect();
        driver.reconnect().await.unwrap();
        assert!(driver.is_connected());
    }
}
