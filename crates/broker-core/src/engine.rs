// crates/broker-core/src/engine.rs

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::framing::{FrameDecoder, DEFAULT_MAX_FRAME_BYTES};
use crate::protocol::{
    BrokerCommand, BrokerError, BrokerEvent, BrokerStats, ConnectionState, DropPolicy, ErrorCode,
    PortConfig, VirtualPortId, VirtualPortSpec,
};
use crate::transport::SerialTransport;

/// Maximum time to wait for a single serial write before reporting a timeout error
/// (protects the engine loop from wedged drivers or deasserted hardware CTS).
const TRANSPORT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

// ── ReconnectPolicy ────────────────────────────────────────────────────────────

/// Exponential backoff reconnect policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub max_attempts: Option<u32>,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 100,
            max_backoff_ms: 5_000,
            max_attempts: None,
        }
    }
}

impl ReconnectPolicy {
    /// Compute the backoff duration for a given attempt (1-indexed).
    ///
    /// Formula: `initial_backoff_ms * 2^(min(attempt-1, 20))`, clamped to `max_backoff_ms`.
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let exp = attempt.saturating_sub(1).min(20);
        let backoff_ms = self.initial_backoff_ms.saturating_mul(1u64 << exp);
        let clamped = backoff_ms.min(self.max_backoff_ms);
        Duration::from_millis(clamped)
    }
}

// ── AtomicBrokerStats ──────────────────────────────────────────────────────────

/// Lock-free atomic counters shared between the engine and all handles/subscribers.
#[derive(Debug)]
pub struct AtomicBrokerStats {
    pub rx_bytes: AtomicU64,
    pub tx_bytes: AtomicU64,
    pub dropped_rx_events: AtomicU64,
    pub dropped_tx_requests: AtomicU64,
    pub reconnect_count: AtomicU64,
}

impl AtomicBrokerStats {
    fn new() -> Self {
        Self {
            rx_bytes: AtomicU64::new(0),
            tx_bytes: AtomicU64::new(0),
            dropped_rx_events: AtomicU64::new(0),
            dropped_tx_requests: AtomicU64::new(0),
            reconnect_count: AtomicU64::new(0),
        }
    }

    fn snapshot(&self, active_readers: usize) -> BrokerStats {
        BrokerStats {
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
            dropped_rx_events: self.dropped_rx_events.load(Ordering::Relaxed),
            dropped_tx_requests: self.dropped_tx_requests.load(Ordering::Relaxed),
            active_readers,
            reconnect_count: self.reconnect_count.load(Ordering::Relaxed),
        }
    }
}

// ── BrokerSubscriber ───────────────────────────────────────────────────────────

/// A subscriber that receives `BrokerEvent`s from the engine via broadcast.
pub struct BrokerSubscriber {
    rx: broadcast::Receiver<BrokerEvent>,
    stats: Arc<AtomicBrokerStats>,
}

impl BrokerSubscriber {
    /// Receive the next event. Returns `None` when the channel is closed.
    ///
    /// On lag (backpressure), increments `dropped_rx_events` and emits a
    /// synthetic `BackpressureDropped` event.
    pub async fn recv(&mut self) -> Option<BrokerEvent> {
        match self.rx.recv().await {
            Ok(evt) => Some(evt),
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                self.stats
                    .dropped_rx_events
                    .fetch_add(skipped, Ordering::Relaxed);
                Some(BrokerEvent::BackpressureDropped {
                    client_id: None,
                    dropped_count: skipped,
                    policy: DropPolicy::DropOldest,
                })
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }

    /// Non-blocking poll for the next event, recording lag as `BackpressureDropped`.
    pub fn try_recv(&mut self) -> Option<BrokerEvent> {
        match self.rx.try_recv() {
            Ok(evt) => Some(evt),
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                self.stats
                    .dropped_rx_events
                    .fetch_add(skipped, Ordering::Relaxed);
                Some(BrokerEvent::BackpressureDropped {
                    client_id: None,
                    dropped_count: skipped,
                    policy: DropPolicy::DropOldest,
                })
            }
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                None
            }
        }
    }
}

// ── BrokerHandle ───────────────────────────────────────────────────────────────

/// Cloneable handle for interacting with a running `BrokerEngine`.
#[derive(Clone)]
pub struct BrokerHandle {
    cmd_tx: mpsc::Sender<BrokerCommand>,
    event_tx: broadcast::Sender<BrokerEvent>,
    stats: Arc<AtomicBrokerStats>,
}

impl BrokerHandle {
    /// Create a new `BrokerSubscriber` for this engine.
    pub fn subscribe(&self) -> BrokerSubscriber {
        BrokerSubscriber {
            rx: self.event_tx.subscribe(),
            stats: Arc::clone(&self.stats),
        }
    }

    /// Send a command to the engine (awaits if the channel is full).
    pub async fn send_command(&self, cmd: BrokerCommand) -> Result<(), BrokerError> {
        self.cmd_tx
            .send(cmd)
            .await
            .map_err(|_| BrokerError::Transport("command channel closed".to_string()))
    }

    /// Try to send a command without awaiting. Returns `Err(BackpressureFull)` if full.
    pub fn try_send_command(&self, cmd: BrokerCommand) -> Result<(), BrokerError> {
        match self.cmd_tx.try_send(cmd) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.stats
                    .dropped_tx_requests
                    .fetch_add(1, Ordering::Relaxed);
                Err(BrokerError::BackpressureFull(
                    "tx command queue full".to_string(),
                ))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(BrokerError::Transport("command channel closed".to_string()))
            }
        }
    }

    /// Return a snapshot of current broker statistics.
    pub fn stats_snapshot(&self) -> BrokerStats {
        self.stats.snapshot(self.event_tx.receiver_count())
    }

    /// Send a `Shutdown` command to gracefully stop the engine.
    pub async fn shutdown(&self) -> Result<(), BrokerError> {
        self.send_command(BrokerCommand::Shutdown).await
    }
}

// ── BrokerEngine ───────────────────────────────────────────────────────────────

/// Spawns and manages the broker engine task.
pub struct BrokerEngine;

impl BrokerEngine {
    /// Spawn a new broker engine backed by the given transport.
    ///
    /// Returns a `BrokerHandle` for sending commands / subscribing to events,
    /// and a `JoinHandle` that resolves when the engine exits.
    pub fn spawn<T: SerialTransport + 'static>(
        config: PortConfig,
        mut transport: T,
        reconnect_policy: ReconnectPolicy,
    ) -> Result<
        (
            BrokerHandle,
            tokio::task::JoinHandle<Result<(), BrokerError>>,
        ),
        BrokerError,
    > {
        config.validate()?;

        let mut decoder = FrameDecoder::new(config.framing, DEFAULT_MAX_FRAME_BYTES)?;

        let (cmd_tx, mut cmd_rx) = mpsc::channel::<BrokerCommand>(config.buffers.tx_queue_capacity);
        let (event_tx, _event_rx) =
            broadcast::channel::<BrokerEvent>(config.buffers.rx_broadcast_capacity);
        let stats = Arc::new(AtomicBrokerStats::new());

        let handle = BrokerHandle {
            cmd_tx: cmd_tx.clone(),
            event_tx: event_tx.clone(),
            stats: Arc::clone(&stats),
        };

        let join_handle = tokio::spawn(async move {
            let mut connected = true;
            let mut current_state = ConnectionState::Connected;
            let mut current_dtr: Option<bool> = None;
            let mut current_rts: Option<bool> = None;
            let mut seq: u64 = 1;
            let mut read_buf = vec![0u8; config.buffers.max_chunk_bytes];
            let mut frames: Vec<Bytes> = Vec::new();
            let mut active_virtual_ports: HashMap<VirtualPortId, VirtualPortSpec> = HashMap::new();

            info!(port = %config.port_name, baud = config.baud_rate, "broker engine connected");
            // Emit initial connected state.
            let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Connected));

            loop {
                if connected {
                    tokio::select! {
                        biased;

                        // ── Commands take priority ──
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(cmd) => {
                                    match cmd {
                                        BrokerCommand::Write { client_id, payload } => {
                                            match tokio::time::timeout(
                                                TRANSPORT_WRITE_TIMEOUT,
                                                transport.write_all(&payload),
                                            )
                                            .await
                                            {
                                                Ok(Ok(bytes_written)) => {
                                                    stats.tx_bytes.fetch_add(bytes_written as u64, Ordering::Relaxed);
                                                    let timestamp_us = SystemTime::now()
                                                        .duration_since(UNIX_EPOCH)
                                                        .map(|d| d.as_micros() as u64)
                                                        .unwrap_or(0);
                                                    let _ = event_tx.send(BrokerEvent::TxAck {
                                                        client_id,
                                                        bytes_written,
                                                    });
                                                    let _ = event_tx.send(BrokerEvent::TxData {
                                                        client_id,
                                                        timestamp_us,
                                                        payload: payload.slice(..bytes_written),
                                                    });
                                                }
                                                Ok(Err(err)) => {
                                                    let _ = event_tx.send(BrokerEvent::Error {
                                                        code: err.code(),
                                                        message: err.to_string(),
                                                    });
                                                }
                                                Err(_) => {
                                                    warn!(port = %config.port_name, client_id, "serial write timed out");
                                                    let _ = event_tx.send(BrokerEvent::Error {
                                                        code: ErrorCode::Io,
                                                        message: "serial write timed out".to_string(),
                                                    });
                                                }
                                            }
                                        }
                                        BrokerCommand::SetBaudRate {
                                            client_id,
                                            request_id,
                                            baud_rate,
                                        } => {
                                            let ok = if baud_rate == 0 {
                                                true
                                            } else {
                                                match transport.set_baud_rate(baud_rate).await {
                                                    Ok(()) => {
                                                        info!(client_id, baud_rate, "serial baud rate changed");
                                                        true
                                                    }
                                                    Err(e) => {
                                                        warn!(client_id, baud_rate, error = %e, "set_baud_rate failed");
                                                        false
                                                    }
                                                }
                                            };
                                            let _ = event_tx.send(BrokerEvent::ControlAck {
                                                client_id,
                                                request_id,
                                                baud_rate: transport.baud_rate(),
                                                dtr: current_dtr,
                                                rts: current_rts,
                                                ok,
                                            });
                                        }
                                        BrokerCommand::SetControlLines {
                                            client_id,
                                            request_id,
                                            dtr,
                                            rts,
                                        } => {
                                            let mut ok = true;
                                            if let Some(level) = dtr {
                                                match transport.set_dtr(level).await {
                                                    Ok(()) => current_dtr = Some(level),
                                                    Err(e) => {
                                                        warn!(client_id, level, error = %e, "set_dtr failed");
                                                        ok = false;
                                                    }
                                                }
                                            }
                                            if let Some(level) = rts {
                                                match transport.set_rts(level).await {
                                                    Ok(()) => current_rts = Some(level),
                                                    Err(e) => {
                                                        warn!(client_id, level, error = %e, "set_rts failed");
                                                        ok = false;
                                                    }
                                                }
                                            }
                                            let _ = event_tx.send(BrokerEvent::ControlAck {
                                                client_id,
                                                request_id,
                                                baud_rate: transport.baud_rate(),
                                                dtr: current_dtr,
                                                rts: current_rts,
                                                ok,
                                            });
                                        }
                                        BrokerCommand::Purge {
                                            client_id,
                                            request_id,
                                            rx,
                                            tx,
                                        } => {
                                            let ok = match transport.purge(rx, tx).await {
                                                Ok(()) => true,
                                                Err(e) => {
                                                    warn!(client_id, rx, tx, error = %e, "purge failed");
                                                    false
                                                }
                                            };
                                            let _ = event_tx.send(BrokerEvent::ControlAck {
                                                client_id,
                                                request_id,
                                                baud_rate: transport.baud_rate(),
                                                dtr: current_dtr,
                                                rts: current_rts,
                                                ok,
                                            });
                                        }
                                        BrokerCommand::SetFraming(mode) => {
                                            if let Err(e) = decoder.set_mode(mode) {
                                                let _ = event_tx.send(BrokerEvent::Error {
                                                    code: e.code(),
                                                    message: e.to_string(),
                                                });
                                            }
                                        }
                                        BrokerCommand::QueryStatus => {
                                            let snap = stats.snapshot(event_tx.receiver_count());
                                            let _ = event_tx.send(BrokerEvent::StatusSnapshot {
                                                state: current_state,
                                                stats: snap,
                                            });
                                        }
                                        BrokerCommand::Disconnect => {
                                            info!(port = %config.port_name, "disconnect requested");
                                            let _ = transport.close().await;
                                            connected = false;
                                            current_state = ConnectionState::Disconnected;
                                            let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                        }
                                        BrokerCommand::Shutdown => {
                                            info!(port = %config.port_name, "shutdown requested");
                                            let _ = transport.close().await;
                                            let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                            return Ok(());
                                        }
                                        BrokerCommand::AddVirtualPort(spec) => {
                                            if spec.id.trim().is_empty() {
                                                let _ = event_tx.send(BrokerEvent::Error {
                                                    code: ErrorCode::InvalidConfig,
                                                    message: "virtual port id cannot be empty".to_string(),
                                                });
                                            } else if active_virtual_ports.contains_key(&spec.id) {
                                                let _ = event_tx.send(BrokerEvent::Error {
                                                    code: ErrorCode::InvalidConfig,
                                                    message: format!("virtual port '{}' already exists", spec.id),
                                                });
                                            } else {
                                                let id = spec.id.clone();
                                                active_virtual_ports.insert(id.clone(), spec);
                                                info!(virtual_port_id = %id, "virtual port added");
                                                let _ = event_tx.send(BrokerEvent::VirtualPortAdded { id });
                                            }
                                        }
                                        BrokerCommand::RemoveVirtualPort { id } => {
                                            if active_virtual_ports.remove(&id).is_some() {
                                                info!(virtual_port_id = %id, "virtual port removed");
                                                let _ = event_tx.send(BrokerEvent::VirtualPortRemoved { id });
                                            } else {
                                                let _ = event_tx.send(BrokerEvent::Error {
                                                    code: ErrorCode::PortNotFound,
                                                    message: format!("virtual port '{}' not found", id),
                                                });
                                            }
                                        }
                                        BrokerCommand::Connect(_) => {
                                            debug!(port = %config.port_name, "connect ignored while already connected");
                                        }
                                    }
                                }
                                None => {
                                    // Command channel closed – shut down.
                                    let _ = transport.close().await;
                                    let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                    return Ok(());
                                }
                            }
                        }

                        // ── Read from transport ──
                        res = transport.read_chunk(&mut read_buf) => {
                            match res {
                                Ok(0) => {
                                    // EOF – treat as disconnect.
                                    let _ = transport.close().await;
                                    let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                    return Ok(());
                                }
                                Ok(n) => {
                                    stats.rx_bytes.fetch_add(n as u64, Ordering::Relaxed);
                                    frames.clear();
                                    match decoder.decode_chunk(&read_buf[..n], &mut frames) {
                                        Ok(()) => {
                                            for frame in frames.drain(..) {
                                                let timestamp_us = SystemTime::now()
                                                    .duration_since(UNIX_EPOCH)
                                                    .map(|d| d.as_micros() as u64)
                                                    .unwrap_or(0);
                                                let _ = event_tx.send(BrokerEvent::RxData {
                                                    seq,
                                                    timestamp_us,
                                                    payload: frame,
                                                });
                                                seq = seq.wrapping_add(1);
                                            }
                                        }
                                        Err(e) => {
                                            frames.clear();
                                            let _ = event_tx.send(BrokerEvent::Error {
                                                code: e.code(),
                                                message: e.to_string(),
                                            });
                                        }
                                    }
                                }
                                Err(err) => {
                                    warn!(port = %config.port_name, error = %err, "transport disconnected; entering reconnect loop");
                                    // Disconnected – enter reconnect loop.
                                    connected = false;
                                    let mut attempt: u32 = 1;
                                    loop {
                                        current_state = ConnectionState::Reconnecting { attempt };
                                        debug!(port = %config.port_name, attempt, "attempting transport reconnect");
                                        let _ = event_tx.send(BrokerEvent::StateChanged(
                                            ConnectionState::Reconnecting { attempt },
                                        ));

                                        // Check max attempts.
                                        if let Some(max) = reconnect_policy.max_attempts {
                                            if attempt > max {
                                                let _ = event_tx.send(BrokerEvent::StateChanged(
                                                    ConnectionState::Disconnected,
                                                ));
                                                return Ok(());
                                            }
                                        }

                                        let backoff = reconnect_policy.backoff_for_attempt(attempt);
                                        let backoff_sleep = tokio::time::sleep(backoff);
                                        tokio::pin!(backoff_sleep);
                                        let mut abort_reconnect = false;

                                        // Wait for backoff or command without resetting the timer on QueryStatus.
                                        loop {
                                            tokio::select! {
                                                biased;
                                                cmd = cmd_rx.recv() => {
                                                    match cmd {
                                                        Some(BrokerCommand::Shutdown) | None => {
                                                            let _ = transport.close().await;
                                                            let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                                            return Ok(());
                                                        }
                                                        Some(BrokerCommand::Disconnect) => {
                                                            let _ = transport.close().await;
                                                            current_state = ConnectionState::Disconnected;
                                                            let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                                                            abort_reconnect = true;
                                                            break;
                                                        }
                                                        Some(BrokerCommand::QueryStatus) => {
                                                            let snap = stats.snapshot(event_tx.receiver_count());
                                                            let _ = event_tx.send(BrokerEvent::StatusSnapshot {
                                                                state: current_state,
                                                                stats: snap,
                                                            });
                                                        }
                                                        Some(BrokerCommand::SetFraming(mode)) => {
                                                            if let Err(e) = decoder.set_mode(mode) {
                                                                let _ = event_tx.send(BrokerEvent::Error {
                                                                    code: e.code(),
                                                                    message: e.to_string(),
                                                                });
                                                            }
                                                        }
                                                        Some(BrokerCommand::AddVirtualPort(spec)) => {
                                                            if spec.id.trim().is_empty() {
                                                                let _ = event_tx.send(BrokerEvent::Error {
                                                                    code: ErrorCode::InvalidConfig,
                                                                    message: "virtual port id cannot be empty".to_string(),
                                                                });
                                                            } else if active_virtual_ports.contains_key(&spec.id) {
                                                                let _ = event_tx.send(BrokerEvent::Error {
                                                                    code: ErrorCode::InvalidConfig,
                                                                    message: format!("virtual port '{}' already exists", spec.id),
                                                                });
                                                            } else {
                                                                let id = spec.id.clone();
                                                                active_virtual_ports.insert(id.clone(), spec);
                                                                let _ = event_tx.send(BrokerEvent::VirtualPortAdded { id });
                                                            }
                                                        }
                                                        Some(BrokerCommand::RemoveVirtualPort { id }) => {
                                                            if active_virtual_ports.remove(&id).is_some() {
                                                                let _ = event_tx.send(BrokerEvent::VirtualPortRemoved { id });
                                                            } else {
                                                                let _ = event_tx.send(BrokerEvent::Error {
                                                                    code: ErrorCode::PortNotFound,
                                                                    message: format!("virtual port '{}' not found", id),
                                                                });
                                                            }
                                                        }
                                                        Some(BrokerCommand::SetBaudRate {
                                                            client_id,
                                                            request_id,
                                                            ..
                                                        })
                                                        | Some(BrokerCommand::SetControlLines {
                                                            client_id,
                                                            request_id,
                                                            ..
                                                        })
                                                        | Some(BrokerCommand::Purge {
                                                            client_id,
                                                            request_id,
                                                            ..
                                                        }) => {
                                                            let _ = event_tx.send(BrokerEvent::ControlAck {
                                                                client_id,
                                                                request_id,
                                                                baud_rate: transport.baud_rate(),
                                                                dtr: current_dtr,
                                                                rts: current_rts,
                                                                ok: false,
                                                            });
                                                        }
                                                        Some(_) => {}
                                                    }
                                                }
                                                _ = &mut backoff_sleep => {
                                                    break;
                                                }
                                            }
                                        }
                                        if abort_reconnect {
                                            break;
                                        }

                                        // Attempt reconnect.
                                        match transport.reconnect().await {
                                            Ok(()) => {
                                                stats.reconnect_count.fetch_add(1, Ordering::Relaxed);
                                                connected = true;
                                                current_state = ConnectionState::Connected;
                                                info!(port = %config.port_name, attempt, "transport reconnected");
                                                let _ = event_tx.send(BrokerEvent::StateChanged(ConnectionState::Connected));
                                                break;
                                            }
                                            Err(_) => {
                                                attempt = attempt.saturating_add(1);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    // Disconnected but not in reconnect loop – only listen for commands.
                    match cmd_rx.recv().await {
                        Some(BrokerCommand::Shutdown) | None => {
                            let _ = transport.close().await;
                            let _ = event_tx
                                .send(BrokerEvent::StateChanged(ConnectionState::Disconnected));
                            return Ok(());
                        }
                        Some(BrokerCommand::Connect(_)) => {
                            // Re-connect requested.
                            match transport.reconnect().await {
                                Ok(()) => {
                                    stats.reconnect_count.fetch_add(1, Ordering::Relaxed);
                                    connected = true;
                                    current_state = ConnectionState::Connected;
                                    let _ = event_tx.send(BrokerEvent::StateChanged(
                                        ConnectionState::Connected,
                                    ));
                                }
                                Err(e) => {
                                    let _ = event_tx.send(BrokerEvent::Error {
                                        code: e.code(),
                                        message: e.to_string(),
                                    });
                                }
                            }
                        }
                        Some(BrokerCommand::QueryStatus) => {
                            let snap = stats.snapshot(event_tx.receiver_count());
                            let _ = event_tx.send(BrokerEvent::StatusSnapshot {
                                state: current_state,
                                stats: snap,
                            });
                        }
                        Some(BrokerCommand::SetFraming(mode)) => {
                            if let Err(e) = decoder.set_mode(mode) {
                                let _ = event_tx.send(BrokerEvent::Error {
                                    code: e.code(),
                                    message: e.to_string(),
                                });
                            }
                        }
                        Some(BrokerCommand::AddVirtualPort(spec)) => {
                            if spec.id.trim().is_empty() {
                                let _ = event_tx.send(BrokerEvent::Error {
                                    code: ErrorCode::InvalidConfig,
                                    message: "virtual port id cannot be empty".to_string(),
                                });
                            } else if active_virtual_ports.contains_key(&spec.id) {
                                let _ = event_tx.send(BrokerEvent::Error {
                                    code: ErrorCode::InvalidConfig,
                                    message: format!("virtual port '{}' already exists", spec.id),
                                });
                            } else {
                                let id = spec.id.clone();
                                active_virtual_ports.insert(id.clone(), spec);
                                let _ = event_tx.send(BrokerEvent::VirtualPortAdded { id });
                            }
                        }
                        Some(BrokerCommand::RemoveVirtualPort { id }) => {
                            if active_virtual_ports.remove(&id).is_some() {
                                let _ = event_tx.send(BrokerEvent::VirtualPortRemoved { id });
                            } else {
                                let _ = event_tx.send(BrokerEvent::Error {
                                    code: ErrorCode::PortNotFound,
                                    message: format!("virtual port '{}' not found", id),
                                });
                            }
                        }
                        Some(BrokerCommand::SetBaudRate {
                            client_id,
                            request_id,
                            ..
                        })
                        | Some(BrokerCommand::SetControlLines {
                            client_id,
                            request_id,
                            ..
                        })
                        | Some(BrokerCommand::Purge {
                            client_id,
                            request_id,
                            ..
                        }) => {
                            let _ = event_tx.send(BrokerEvent::ControlAck {
                                client_id,
                                request_id,
                                baud_rate: transport.baud_rate(),
                                dtr: current_dtr,
                                rts: current_rts,
                                ok: false,
                            });
                        }
                        Some(_) => {
                            // Ignore other commands while disconnected.
                        }
                    }
                }
            }
        });

        Ok((handle, join_handle))
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BufferPolicy, FramingMode};
    use crate::transport::{MockFault, MockSerialConfig, MockSerialDriver};
    use bytes::Bytes;

    fn test_config() -> PortConfig {
        PortConfig {
            port_name: "/dev/mock0".to_string(),
            baud_rate: 9600,
            buffers: BufferPolicy {
                rx_broadcast_capacity: 64,
                tx_queue_capacity: 64,
                max_chunk_bytes: 4096,
                drop_policy: DropPolicy::DropOldest,
            },
            ..PortConfig::default()
        }
    }

    fn mock_transport(
        config: MockSerialConfig,
    ) -> (MockSerialDriver, crate::transport::MockSerialHandle) {
        MockSerialDriver::pair(config).expect("create mock pair")
    }

    // ── RX fan-out to 2 subscribers ────────────────────────────────────────────

    #[tokio::test]
    async fn rx_fanout_two_subscribers() {
        let mock_cfg = MockSerialConfig {
            loopback: false,
            ..Default::default()
        };

        let (transport, mock_handle) = mock_transport(mock_cfg);
        let (handle, join) =
            BrokerEngine::spawn(test_config(), transport, ReconnectPolicy::default())
                .expect("spawn engine");

        let mut sub1 = handle.subscribe();
        let mut sub2 = handle.subscribe();

        let evt1 = sub1.recv().await;
        assert!(matches!(
            evt1,
            Some(BrokerEvent::StateChanged(ConnectionState::Connected))
        ));
        let evt2 = sub2.recv().await;
        assert!(matches!(
            evt2,
            Some(BrokerEvent::StateChanged(ConnectionState::Connected))
        ));

        mock_handle.inject_rx(b"hello").expect("inject rx");

        let evt1 = sub1.recv().await;
        match evt1 {
            Some(BrokerEvent::RxData { payload, seq, .. }) => {
                assert_eq!(&payload[..], b"hello");
                assert_eq!(seq, 1);
            }
            other => panic!("expected RxData, got {:?}", other),
        }

        let evt2 = sub2.recv().await;
        match evt2 {
            Some(BrokerEvent::RxData { payload, seq, .. }) => {
                assert_eq!(&payload[..], b"hello");
                assert_eq!(seq, 1);
            }
            other => panic!("expected RxData, got {:?}", other),
        }

        handle.shutdown().await.ok();
        let _ = join.await;
    }

    // ── TX Write -> TxAck ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn tx_write_produces_txack() {
        let mock_cfg = MockSerialConfig {
            loopback: false,
            ..Default::default()
        };

        let (transport, mut mock_handle) = mock_transport(mock_cfg);
        let (handle, join) =
            BrokerEngine::spawn(test_config(), transport, ReconnectPolicy::default())
                .expect("spawn engine");

        let mut sub = handle.subscribe();
        let _ = sub.recv().await; // StateChanged(Connected)

        handle
            .send_command(BrokerCommand::Write {
                client_id: 42,
                payload: Bytes::from_static(b"AT\r\n"),
            })
            .await
            .expect("send write");

        let mut got_txack = false;
        for _ in 0..10 {
            if let Some(BrokerEvent::TxAck {
                client_id,
                bytes_written,
            }) = sub.recv().await
            {
                assert_eq!(client_id, 42);
                assert_eq!(bytes_written, 4);
                got_txack = true;
                break;
            }
        }
        assert!(got_txack, "expected TxAck event");
        let written = mock_handle.recv_tx().await.expect("peer received tx");
        assert_eq!(&written[..], b"AT\r\n");

        handle.shutdown().await.ok();
        let _ = join.await;
    }

    // ── SetFraming ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn set_framing_command() {
        let mock_cfg = MockSerialConfig {
            loopback: false,
            ..Default::default()
        };

        let (transport, mock_handle) = mock_transport(mock_cfg);
        let (handle, join) =
            BrokerEngine::spawn(test_config(), transport, ReconnectPolicy::default())
                .expect("spawn engine");

        let mut sub = handle.subscribe();
        let _ = sub.recv().await; // StateChanged(Connected)

        handle
            .send_command(BrokerCommand::SetFraming(FramingMode::Line {
                delimiter: b'\n',
            }))
            .await
            .expect("set framing");

        tokio::time::sleep(Duration::from_millis(20)).await;
        mock_handle.inject_rx(b"line1\n").expect("inject line");

        let mut got_line = false;
        for _ in 0..10 {
            if let Some(BrokerEvent::RxData { payload, .. }) = sub.recv().await {
                assert_eq!(&payload[..], b"line1");
                got_line = true;
                break;
            }
        }
        assert!(got_line, "expected framed line");

        handle.shutdown().await.ok();
        let _ = join.await;
    }

    // ── QueryStatus ────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn query_status_returns_snapshot() {
        let mock_cfg = MockSerialConfig {
            loopback: false,
            ..Default::default()
        };

        let (transport, _mock_handle) = mock_transport(mock_cfg);
        let (handle, join) =
            BrokerEngine::spawn(test_config(), transport, ReconnectPolicy::default())
                .expect("spawn engine");

        let mut sub = handle.subscribe();
        let _ = sub.recv().await; // StateChanged(Connected)

        handle
            .send_command(BrokerCommand::QueryStatus)
            .await
            .expect("query status");

        let mut got_status = false;
        for _ in 0..10 {
            if let Some(BrokerEvent::StatusSnapshot { state, stats }) = sub.recv().await {
                assert_eq!(state, ConnectionState::Connected);
                assert!(stats.active_readers >= 1);
                got_status = true;
                break;
            }
        }
        assert!(got_status, "expected StatusSnapshot");

        handle.shutdown().await.ok();
        let _ = join.await;
    }

    // ── DisconnectAfterBytes -> exponential backoff reconnect ──────────────────

    #[tokio::test]
    async fn disconnect_triggers_reconnect_with_backoff() {
        let mock_cfg = MockSerialConfig {
            loopback: false,
            fault: MockFault::DisconnectAfterBytes(6),
            ..Default::default()
        };

        let (transport, mock_handle) = mock_transport(mock_cfg);
        let policy = ReconnectPolicy {
            initial_backoff_ms: 10,
            max_backoff_ms: 100,
            max_attempts: Some(5),
        };

        let (handle, join) =
            BrokerEngine::spawn(test_config(), transport, policy).expect("spawn engine");

        let mut sub = handle.subscribe();

        let evt = sub.recv().await;
        assert!(matches!(
            evt,
            Some(BrokerEvent::StateChanged(ConnectionState::Connected))
        ));

        mock_handle
            .inject_rx(b"first")
            .expect("inject first 5 bytes");
        let evt = sub.recv().await;
        match evt {
            Some(BrokerEvent::RxData { payload, .. }) => {
                assert_eq!(&payload[..], b"first");
            }
            other => panic!("expected RxData, got {:?}", other),
        }

        // Allow reconnect once disconnect occurs, then trigger DisconnectAfterBytes(6).
        mock_handle.allow_reconnect();
        mock_handle
            .inject_rx(b"X")
            .expect("inject 6th byte to trigger fault");

        let mut saw_reconnecting = false;
        let mut saw_reconnected = false;
        for _ in 0..20 {
            if let Some(evt) = sub.recv().await {
                match evt {
                    BrokerEvent::StateChanged(ConnectionState::Reconnecting { attempt }) => {
                        assert_eq!(attempt, 1);
                        saw_reconnecting = true;
                    }
                    BrokerEvent::StateChanged(ConnectionState::Connected) if saw_reconnecting => {
                        saw_reconnected = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        assert!(saw_reconnecting, "expected Reconnecting state");
        assert!(saw_reconnected, "expected reconnection to Connected");

        let stats = handle.stats_snapshot();
        assert!(stats.reconnect_count >= 1);

        handle.shutdown().await.ok();
        let _ = join.await;
    }

    // ── ReconnectPolicy unit tests ─────────────────────────────────────────────

    #[test]
    fn reconnect_policy_backoff_exponential() {
        let policy = ReconnectPolicy {
            initial_backoff_ms: 100,
            max_backoff_ms: 5_000,
            max_attempts: None,
        };

        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(100));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_millis(200));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_millis(400));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_millis(800));
        assert_eq!(policy.backoff_for_attempt(20), Duration::from_millis(5_000));
        assert_eq!(
            policy.backoff_for_attempt(100),
            Duration::from_millis(5_000)
        );
    }

    #[test]
    fn reconnect_policy_default() {
        let policy = ReconnectPolicy::default();
        assert_eq!(policy.initial_backoff_ms, 100);
        assert_eq!(policy.max_backoff_ms, 5_000);
        assert_eq!(policy.max_attempts, None);
    }
}
