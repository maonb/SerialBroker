//! Local-only RFC2217 (Telnet COM Port Control, RFC 2217) virtual port server.
//!
//! Enables flashing and control tools such as `esptool` / `idf.py` to connect via
//! `rfc2217://127.0.0.1:<port>` with runtime baud rate, DTR, RTS, and buffer purge control.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch, Mutex};

use crate::engine::BrokerHandle;
use crate::protocol::{BrokerCommand, BrokerEvent, VirtualPortSpec};

/// Client ID range reserved for RFC2217 sessions (`[BASE, END)`) so UIs can distinguish
/// raw binary flashing streams from GUI (`0`), TCP/Unix (`1..10_000`), and PTY (`100_000+`) clients.
pub const RFC2217_CLIENT_ID_BASE: u64 = 10_000;
pub const RFC2217_CLIENT_ID_END: u64 = 100_000;

/// Returns `true` if `client_id` belongs to an RFC2217 virtual port client.
pub const fn is_rfc2217_client_id(client_id: u64) -> bool {
    client_id >= RFC2217_CLIENT_ID_BASE && client_id < RFC2217_CLIENT_ID_END
}

const OUTBOUND_QUEUE_CAPACITY: usize = 256;
const CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(2);
const DTR_COALESCE_WINDOW: Duration = Duration::from_millis(200);
const RFC2217_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

// ── Telnet & RFC2217 protocol constants ───────────────────────────────────────

const IAC: u8 = 255;
const DONT: u8 = 254;
const DO: u8 = 253;
const WONT: u8 = 252;
const WILL: u8 = 251;
const SB: u8 = 250;
const SE: u8 = 240;

const OPT_BINARY: u8 = 0;
const OPT_SGA: u8 = 3;
const OPT_COM_PORT: u8 = 44;

// RFC2217 client -> server subnegotiation commands
const SIGNATURE: u8 = 0;
const SET_BAUDRATE: u8 = 1;
const SET_DATASIZE: u8 = 2;
const SET_PARITY: u8 = 3;
const SET_STOPSIZE: u8 = 4;
const SET_CONTROL: u8 = 5;
const SET_LINESTATE_MASK: u8 = 10;
const SET_MODEMSTATE_MASK: u8 = 11;
const PURGE_DATA: u8 = 12;

// Server -> client reply offset
const SERVER_REPLY_OFFSET: u8 = 100;

// ── Escaping helpers ──────────────────────────────────────────────────────────

/// Escape `0xFF` (`IAC`) bytes as `0xFF 0xFF` for Telnet wire framing.
pub fn escape_iac(data: &[u8]) -> Vec<u8> {
    let extra = data.iter().filter(|&&b| b == IAC).count();
    let mut out = Vec::with_capacity(data.len() + extra);
    for &b in data {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out
}

/// Build an RFC2217 subnegotiation frame: `IAC SB OPT_COM_PORT <cmd> <escaped payload> IAC SE`.
fn build_sb_reply(cmd: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(7 + payload.len() * 2);
    out.push(IAC);
    out.push(SB);
    out.push(OPT_COM_PORT);
    out.push(cmd);
    for &b in payload {
        out.push(b);
        if b == IAC {
            out.push(IAC);
        }
    }
    out.push(IAC);
    out.push(SE);
    out
}

// ── Control ack tracking ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct ControlAckInfo {
    baud_rate: u32,
    dtr: Option<bool>,
    rts: Option<bool>,
    #[allow(dead_code)]
    ok: bool,
}

type PendingAcks = Arc<Mutex<HashMap<u64, oneshot::Sender<ControlAckInfo>>>>;

struct BusyGuard(Arc<AtomicBool>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn send_control_and_wait(
    handle: &BrokerHandle,
    pending: &PendingAcks,
    req_counter: &AtomicU64,
    build_cmd: impl FnOnce(u64) -> BrokerCommand,
) -> Option<ControlAckInfo> {
    let req_id = req_counter.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    {
        let mut map = pending.lock().await;
        map.insert(req_id, tx);
    }
    if handle.send_command(build_cmd(req_id)).await.is_err() {
        let mut map = pending.lock().await;
        map.remove(&req_id);
        return None;
    }
    match tokio::time::timeout(CONTROL_ACK_TIMEOUT, rx).await {
        Ok(Ok(info)) => Some(info),
        _ => {
            let mut map = pending.lock().await;
            map.remove(&req_id);
            None
        }
    }
}

// ── Telnet parser state ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Data,
    Iac,
    Negotiate(u8),
    Subnegotiate,
    SubnegotiateIac,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedItem {
    Negotiate { cmd: u8, opt: u8 },
    Subnegotiate(Vec<u8>),
}

struct TelnetParser {
    state: ParseState,
    sb_buf: Vec<u8>,
}

impl TelnetParser {
    fn new() -> Self {
        Self {
            state: ParseState::Data,
            sb_buf: Vec::with_capacity(32),
        }
    }

    fn feed(&mut self, bytes: &[u8], out: &mut Vec<ParsedItem>, serial_data: &mut Vec<u8>) {
        for &b in bytes {
            match self.state {
                ParseState::Data => {
                    if b == IAC {
                        self.state = ParseState::Iac;
                    } else {
                        serial_data.push(b);
                    }
                }
                ParseState::Iac => match b {
                    IAC => {
                        serial_data.push(IAC);
                        self.state = ParseState::Data;
                    }
                    WILL | WONT | DO | DONT => {
                        self.state = ParseState::Negotiate(b);
                    }
                    SB => {
                        self.sb_buf.clear();
                        self.state = ParseState::Subnegotiate;
                    }
                    _ => {
                        self.state = ParseState::Data;
                    }
                },
                ParseState::Negotiate(cmd) => {
                    out.push(ParsedItem::Negotiate { cmd, opt: b });
                    self.state = ParseState::Data;
                }
                ParseState::Subnegotiate => {
                    if b == IAC {
                        self.state = ParseState::SubnegotiateIac;
                    } else if self.sb_buf.len() < 128 {
                        self.sb_buf.push(b);
                    }
                }
                ParseState::SubnegotiateIac => match b {
                    IAC => {
                        if self.sb_buf.len() < 128 {
                            self.sb_buf.push(IAC);
                        }
                        self.state = ParseState::Subnegotiate;
                    }
                    SE => {
                        let buf = std::mem::take(&mut self.sb_buf);
                        out.push(ParsedItem::Subnegotiate(buf));
                        self.state = ParseState::Data;
                    }
                    _ => {
                        self.state = ParseState::Data;
                    }
                },
            }
        }
    }
}

// ── Accept loop ───────────────────────────────────────────────────────────────

/// Spawn the accept loop for a local-only RFC2217 TCP loopback server.
/// Only one RFC2217 client is allowed at a time to protect control lines and baud rate.
pub fn spawn_rfc2217_accept_loop(
    listener: TcpListener,
    spec: VirtualPortSpec,
    handle: BrokerHandle,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let client_counter = Arc::new(AtomicU64::new(RFC2217_CLIENT_ID_BASE));
        let busy = Arc::new(AtomicBool::new(false));
        loop {
            tokio::select! {
                result = listener.accept() => {
                    match result {
                        Ok((stream, peer_addr)) => {
                            if busy
                                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                                .is_err()
                            {
                                tracing::warn!(
                                    port_id = %spec.id,
                                    %peer_addr,
                                    "RFC2217 connection rejected: another client is active"
                                );
                                drop(stream);
                                continue;
                            }
                            let _ = stream.set_nodelay(true);
                            let raw_id = client_counter.fetch_add(1, Ordering::Relaxed);
                            let span = RFC2217_CLIENT_ID_END - RFC2217_CLIENT_ID_BASE;
                            let client_id = RFC2217_CLIENT_ID_BASE + ((raw_id - RFC2217_CLIENT_ID_BASE) % span);
                            let port_id = spec.id.clone();
                            let read_only = spec.read_only;
                            let handle = handle.clone();
                            let client_shutdown_rx = shutdown_rx.clone();
                            let guard = BusyGuard(Arc::clone(&busy));
                            tracing::info!(
                                port_id = %port_id,
                                client_id,
                                %peer_addr,
                                read_only,
                                "RFC2217 client connected"
                            );
                            tokio::spawn(async move {
                                let _guard = guard;
                                handle_rfc2217_client(stream, client_id, handle, read_only, client_shutdown_rx).await;
                                tracing::info!(port_id = %port_id, client_id, "RFC2217 client disconnected");
                            });
                        }
                        Err(e) => {
                            tracing::warn!(port_id = %spec.id, error = %e, "RFC2217 accept error");
                        }
                    }
                }
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    tracing::debug!(port_id = %spec.id, "RFC2217 accept loop shutting down");
                    break;
                }
            }
        }
    })
}

async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        if *rx.borrow() {
            return;
        }
    }
}

// ── Client session handler ────────────────────────────────────────────────────

async fn handle_rfc2217_client(
    stream: tokio::net::TcpStream,
    client_id: u64,
    handle: BrokerHandle,
    read_only: bool,
    mut server_shutdown_rx: watch::Receiver<bool>,
) {
    let (mut reader, mut writer) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(OUTBOUND_QUEUE_CAPACITY);
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let pending: PendingAcks = Arc::new(Mutex::new(HashMap::new()));
    let req_counter = Arc::new(AtomicU64::new(1));

    // Writer task: serialize all outbound Telnet replies and escaped RX bytes
    let write_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut stop_rx) => {
                    break;
                }
                chunk = out_rx.recv() => {
                    match chunk {
                        Some(data) => {
                            let write_res = tokio::select! {
                                biased;
                                _ = wait_for_shutdown(&mut stop_rx) => break,
                                res = tokio::time::timeout(RFC2217_WRITE_TIMEOUT, writer.write_all(&data)) => res,
                            };
                            if !matches!(write_res, Ok(Ok(()))) {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }
    });

    // Event task: forward RX data (IAC-escaped) and resolve ControlAck oneshots
    let mut subscriber = handle.subscribe();
    let out_tx_evt = out_tx.clone();
    let pending_evt = Arc::clone(&pending);
    let mut stop_rx_evt = stop_tx.subscribe();
    let event_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut stop_rx_evt) => {
                    break;
                }
                evt = subscriber.recv() => {
                    match evt {
                        Some(BrokerEvent::RxData { payload, .. }) => {
                            let escaped = escape_iac(&payload);
                            // Never block ControlAck delivery or shutdown on a slow client.
                            match out_tx_evt.try_send(escaped) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    tracing::debug!(client_id, "RFC2217 outbound queue full; dropping RX chunk");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        Some(BrokerEvent::ControlAck {
                            client_id: ack_cid,
                            request_id,
                            baud_rate,
                            dtr,
                            rts,
                            ok,
                        }) if ack_cid == client_id => {
                            let sender = {
                                let mut map = pending_evt.lock().await;
                                map.remove(&request_id)
                            };
                            if let Some(tx) = sender {
                                let _ = tx.send(ControlAckInfo {
                                    baud_rate,
                                    dtr,
                                    rts,
                                    ok,
                                });
                            }
                        }
                        Some(_) => {}
                        None => break,
                    }
                }
            }
        }
    });

    // Record initial baud rate so we can restore it cleanly on disconnect
    let initial_baud = send_control_and_wait(&handle, &pending, &req_counter, |request_id| {
        BrokerCommand::SetBaudRate {
            client_id,
            request_id,
            baud_rate: 0,
        }
    })
    .await
    .map(|info| info.baud_rate)
    .unwrap_or(0);
    let mut current_baud = initial_baud;

    // Initial Telnet option advertisement
    let init_negotiation = vec![
        IAC,
        WILL,
        OPT_BINARY,
        IAC,
        DO,
        OPT_BINARY,
        IAC,
        WILL,
        OPT_SGA,
        IAC,
        DO,
        OPT_SGA,
        IAC,
        WILL,
        OPT_COM_PORT,
    ];
    let _ = out_tx.send(init_negotiation).await;

    // Reader / parser loop
    let mut parser = TelnetParser::new();
    let mut read_buf = [0u8; 4096];
    let mut items = Vec::with_capacity(8);
    let mut serial_data = Vec::with_capacity(4096);
    // Coalesce DTR=ON arriving while RTS=ON with the following RTS=OFF so pyserial's
    // ~50ms RFC2217 round-trip gap never leaves the ESP32 auto-reset circuit at (DTR=1, RTS=1).
    let mut tracked_rts = false;
    let mut deferred_dtr_on: Option<tokio::time::Instant> = None;

    loop {
        let read_res = if let Some(deadline) = deferred_dtr_on {
            tokio::select! {
                res = reader.read(&mut read_buf) => res,
                _ = tokio::time::sleep_until(deadline) => {
                    deferred_dtr_on = None;
                    let req_id = req_counter.fetch_add(1, Ordering::Relaxed);
                    let _ = handle
                        .send_command(BrokerCommand::SetControlLines {
                            client_id,
                            request_id: req_id,
                            dtr: Some(true),
                            rts: None,
                        })
                        .await;
                    continue;
                }
                _ = wait_for_shutdown(&mut server_shutdown_rx) => break,
            }
        } else {
            tokio::select! {
                res = reader.read(&mut read_buf) => res,
                _ = wait_for_shutdown(&mut server_shutdown_rx) => break,
            }
        };

        match read_res {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                items.clear();
                serial_data.clear();
                parser.feed(&read_buf[..n], &mut items, &mut serial_data);

                if !serial_data.is_empty() && !read_only {
                    // Flush any deferred DTR=ON before writing serial bytes.
                    if deferred_dtr_on.take().is_some() {
                        let req_id = req_counter.fetch_add(1, Ordering::Relaxed);
                        let _ = handle
                            .send_command(BrokerCommand::SetControlLines {
                                client_id,
                                request_id: req_id,
                                dtr: Some(true),
                                rts: None,
                            })
                            .await;
                    }
                    let cmd = BrokerCommand::Write {
                        client_id,
                        payload: Bytes::copy_from_slice(&serial_data),
                    };
                    if handle.send_command(cmd).await.is_err() {
                        break;
                    }
                }

                for item in items.drain(..) {
                    match item {
                        ParsedItem::Negotiate { cmd, opt } => {
                            let supported = matches!(opt, OPT_BINARY | OPT_SGA | OPT_COM_PORT);
                            let reply = match cmd {
                                DO => Some([IAC, if supported { WILL } else { WONT }, opt]),
                                WILL => Some([IAC, if supported { DO } else { DONT }, opt]),
                                DONT | WONT => None,
                                _ => None,
                            };
                            if let Some(r) = reply {
                                if out_tx.send(r.to_vec()).await.is_err() {
                                    break;
                                }
                            }
                        }
                        ParsedItem::Subnegotiate(buf) => {
                            if buf.len() < 2 || buf[0] != OPT_COM_PORT {
                                continue;
                            }
                            let sub_cmd = buf[1];
                            let args = &buf[2..];
                            let reply_cmd = sub_cmd.wrapping_add(SERVER_REPLY_OFFSET);

                            let reply_bytes: Option<Vec<u8>> = match sub_cmd {
                                SIGNATURE => Some(build_sb_reply(reply_cmd, b"SerialBroker")),
                                SET_BAUDRATE if args.len() >= 4 => {
                                    let req_baud =
                                        u32::from_be_bytes([args[0], args[1], args[2], args[3]]);
                                    if read_only {
                                        Some(build_sb_reply(reply_cmd, &current_baud.to_be_bytes()))
                                    } else {
                                        let ack = send_control_and_wait(
                                            &handle,
                                            &pending,
                                            &req_counter,
                                            |request_id| BrokerCommand::SetBaudRate {
                                                client_id,
                                                request_id,
                                                baud_rate: req_baud,
                                            },
                                        )
                                        .await;
                                        let actual =
                                            ack.map(|a| a.baud_rate).unwrap_or(current_baud);
                                        current_baud = actual;
                                        Some(build_sb_reply(reply_cmd, &actual.to_be_bytes()))
                                    }
                                }
                                SET_DATASIZE | SET_PARITY | SET_STOPSIZE | SET_LINESTATE_MASK
                                | SET_MODEMSTATE_MASK => {
                                    let val = args.first().copied().unwrap_or(0);
                                    Some(build_sb_reply(reply_cmd, &[val]))
                                }
                                SET_CONTROL if !args.is_empty() => {
                                    let val = args[0];
                                    if read_only {
                                        Some(build_sb_reply(reply_cmd, &[val]))
                                    } else {
                                        match val {
                                            // Query DTR
                                            7 => {
                                                let code = if deferred_dtr_on.is_some() {
                                                    8
                                                } else {
                                                    let ack = send_control_and_wait(
                                                        &handle,
                                                        &pending,
                                                        &req_counter,
                                                        |request_id| {
                                                            BrokerCommand::SetControlLines {
                                                                client_id,
                                                                request_id,
                                                                dtr: None,
                                                                rts: None,
                                                            }
                                                        },
                                                    )
                                                    .await;
                                                    if ack.and_then(|a| a.dtr).unwrap_or(false) {
                                                        8
                                                    } else {
                                                        9
                                                    }
                                                };
                                                Some(build_sb_reply(reply_cmd, &[code]))
                                            }
                                            // Set DTR ON / OFF (coalesce DTR=ON while RTS=ON with RTS=OFF for ESP32 auto-reset)
                                            8 | 9 => {
                                                let level = val == 8;
                                                if level && tracked_rts {
                                                    deferred_dtr_on = Some(
                                                        tokio::time::Instant::now()
                                                            + DTR_COALESCE_WINDOW,
                                                    );
                                                } else {
                                                    deferred_dtr_on = None;
                                                    let req_id =
                                                        req_counter.fetch_add(1, Ordering::Relaxed);
                                                    let _ = handle
                                                        .send_command(
                                                            BrokerCommand::SetControlLines {
                                                                client_id,
                                                                request_id: req_id,
                                                                dtr: Some(level),
                                                                rts: None,
                                                            },
                                                        )
                                                        .await;
                                                }
                                                Some(build_sb_reply(reply_cmd, &[val]))
                                            }
                                            // Query RTS
                                            10 => {
                                                let ack = send_control_and_wait(
                                                    &handle,
                                                    &pending,
                                                    &req_counter,
                                                    |request_id| BrokerCommand::SetControlLines {
                                                        client_id,
                                                        request_id,
                                                        dtr: None,
                                                        rts: None,
                                                    },
                                                )
                                                .await;
                                                let code =
                                                    if ack.and_then(|a| a.rts).unwrap_or(false) {
                                                        11
                                                    } else {
                                                        12
                                                    };
                                                Some(build_sb_reply(reply_cmd, &[code]))
                                            }
                                            // Set RTS ON / OFF (flush deferred DTR=ON atomically with RTS=OFF)
                                            11 | 12 => {
                                                let level = val == 11;
                                                tracked_rts = level;
                                                let dtr_update =
                                                    if !level && deferred_dtr_on.take().is_some() {
                                                        Some(true)
                                                    } else {
                                                        None
                                                    };
                                                let req_id =
                                                    req_counter.fetch_add(1, Ordering::Relaxed);
                                                let _ = handle
                                                    .send_command(BrokerCommand::SetControlLines {
                                                        client_id,
                                                        request_id: req_id,
                                                        dtr: dtr_update,
                                                        rts: Some(level),
                                                    })
                                                    .await;
                                                Some(build_sb_reply(reply_cmd, &[val]))
                                            }
                                            _ => Some(build_sb_reply(reply_cmd, &[val])),
                                        }
                                    }
                                }
                                PURGE_DATA if !args.is_empty() => {
                                    let val = args[0];
                                    if !read_only {
                                        let rx = matches!(val, 1 | 3);
                                        let tx = matches!(val, 2 | 3);
                                        let _ = send_control_and_wait(
                                            &handle,
                                            &pending,
                                            &req_counter,
                                            |request_id| BrokerCommand::Purge {
                                                client_id,
                                                request_id,
                                                rx,
                                                tx,
                                            },
                                        )
                                        .await;
                                    }
                                    Some(build_sb_reply(reply_cmd, &[val]))
                                }
                                _ => None,
                            };

                            if let Some(bytes) = reply_bytes {
                                if out_tx.send(bytes).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Restore original baud rate & release DTR/RTS lines after flashing finishes
    // (skip waiting when the server itself is shutting down).
    if !read_only && !*server_shutdown_rx.borrow() {
        if initial_baud > 0 && current_baud != initial_baud {
            let _ = send_control_and_wait(&handle, &pending, &req_counter, |request_id| {
                BrokerCommand::SetBaudRate {
                    client_id,
                    request_id,
                    baud_rate: initial_baud,
                }
            })
            .await;
        }
        let _ = send_control_and_wait(&handle, &pending, &req_counter, |request_id| {
            BrokerCommand::SetControlLines {
                client_id,
                request_id,
                dtr: Some(false),
                rts: Some(false),
            }
        })
        .await;
    }

    let _ = stop_tx.send(true);
    let event_abort = event_task.abort_handle();
    if tokio::time::timeout(Duration::from_millis(500), event_task)
        .await
        .is_err()
    {
        event_abort.abort();
    }
    let write_abort = write_task.abort_handle();
    if tokio::time::timeout(Duration::from_millis(500), write_task)
        .await
        .is_err()
    {
        write_abort.abort();
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{BrokerEngine, ReconnectPolicy};
    use crate::protocol::{PortConfig, VirtualPortKind};
    use crate::transport::{
        BoundEndpoint, IpcAuthPolicy, IpcServer, MockSerialConfig, MockSerialDriver,
    };

    #[test]
    fn client_id_range_excludes_gui_ipc_and_pty() {
        assert!(!is_rfc2217_client_id(0));
        assert!(!is_rfc2217_client_id(1));
        assert!(!is_rfc2217_client_id(9_999));
        assert!(is_rfc2217_client_id(10_000));
        assert!(is_rfc2217_client_id(99_999));
        assert!(!is_rfc2217_client_id(100_000));
        assert!(!is_rfc2217_client_id(100_042));
    }

    #[test]
    fn escape_and_parse_iac_roundtrip() {
        let raw = [0x01u8, 0xFF, 0x02, 0xFF, 0xFF, 0x03];
        let escaped = escape_iac(&raw);
        assert_eq!(
            escaped,
            [0x01, 0xFF, 0xFF, 0x02, 0xFF, 0xFF, 0xFF, 0xFF, 0x03]
        );

        let mut parser = TelnetParser::new();
        let mut items = Vec::new();
        let mut data = Vec::new();
        parser.feed(&escaped, &mut items, &mut data);
        assert!(items.is_empty());
        assert_eq!(data, raw);
    }

    #[tokio::test]
    async fn rfc2217_baud_dtr_rts_purge_and_restore() {
        let mock_cfg = MockSerialConfig {
            baud_rate: 115_200,
            loopback: false,
            ..MockSerialConfig::default()
        };
        let (driver, mock_handle) = MockSerialDriver::pair(mock_cfg).expect("mock pair");
        let port_cfg = PortConfig {
            baud_rate: 115_200,
            ..PortConfig::default()
        };
        let (handle, engine_task) =
            BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default()).expect("spawn");

        let spec = VirtualPortSpec {
            id: "esp-flash".to_string(),
            kind: VirtualPortKind::Rfc2217 { port: 0 },
            read_only: false,
        };
        let server = IpcServer::bind(spec, handle.clone(), IpcAuthPolicy::default())
            .await
            .expect("bind rfc2217");
        let addr = match server.endpoint() {
            BoundEndpoint::Rfc2217(addr) => *addr,
            other => panic!("unexpected endpoint: {other:?}"),
        };

        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");

        // Drain initial telnet negotiation bytes
        let mut buf = [0u8; 256];
        let _ = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
            .await
            .expect("init timeout")
            .expect("init read");

        // SET_BAUDRATE 460800
        let baud_bytes = 460_800u32.to_be_bytes();
        let mut cmd = vec![IAC, SB, OPT_COM_PORT, SET_BAUDRATE];
        cmd.extend_from_slice(&escape_iac(&baud_bytes));
        cmd.extend_from_slice(&[IAC, SE]);
        client.write_all(&cmd).await.expect("send baud");
        let n = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("baud ack timeout")
            .expect("baud ack read");
        assert!(buf[..n]
            .windows(4)
            .any(|w| w == [IAC, SB, OPT_COM_PORT, 101]));
        assert_eq!(mock_handle.baud_rate(), 460_800);

        // SET_CONTROL DTR ON (8)
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 8, IAC, SE])
            .await
            .expect("send dtr on");
        let _ = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("dtr ack");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(mock_handle.dtr());

        // SET_CONTROL RTS ON (11)
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 11, IAC, SE])
            .await
            .expect("send rts on");
        let _ = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("rts ack");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(mock_handle.rts());

        // PURGE_DATA RX+TX (3)
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, PURGE_DATA, 3, IAC, SE])
            .await
            .expect("send purge");
        let _ = tokio::time::timeout(Duration::from_secs(2), client.read(&mut buf))
            .await
            .expect("purge ack");

        // Disconnect client -> broker must restore baud rate to 115200 & release DTR/RTS
        drop(client);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(mock_handle.baud_rate(), 115_200);
        assert!(!mock_handle.dtr());
        assert!(!mock_handle.rts());

        server.shutdown().await;
        let _ = handle.shutdown().await;
        let _ = engine_task.await;
    }

    #[tokio::test]
    async fn rfc2217_coalesces_dtr_on_and_rts_off_for_esp32_reset() {
        let mock_cfg = MockSerialConfig {
            baud_rate: 115_200,
            loopback: false,
            ..MockSerialConfig::default()
        };
        let (driver, mock_handle) = MockSerialDriver::pair(mock_cfg).expect("mock pair");
        let port_cfg = PortConfig {
            baud_rate: 115_200,
            ..PortConfig::default()
        };
        let (handle, engine_task) =
            BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default()).expect("spawn");

        let spec = VirtualPortSpec {
            id: "esp-reset".to_string(),
            kind: VirtualPortKind::Rfc2217 { port: 0 },
            read_only: false,
        };
        let server = IpcServer::bind(spec, handle.clone(), IpcAuthPolicy::default())
            .await
            .expect("bind rfc2217");
        let addr = match server.endpoint() {
            BoundEndpoint::Rfc2217(addr) => *addr,
            other => panic!("unexpected endpoint: {other:?}"),
        };

        let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let mut buf = [0u8; 256];
        let _ = tokio::time::timeout(Duration::from_secs(1), client.read(&mut buf))
            .await
            .expect("init read");

        // 1. ClassicReset step 1: DTR=OFF (9), RTS=ON (11)
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 9, IAC, SE])
            .await
            .unwrap();
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 11, IAC, SE])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!mock_handle.dtr());
        assert!(mock_handle.rts());

        // 2. ClassicReset step 2: DTR=ON (8) while RTS=ON must be deferred for >50ms
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 8, IAC, SE])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!mock_handle.dtr(), "DTR=ON must be held until RTS=OFF");
        assert!(mock_handle.rts());

        // 3. RTS=OFF (12) flushes DTR=ON + RTS=OFF atomically
        client
            .write_all(&[IAC, SB, OPT_COM_PORT, SET_CONTROL, 12, IAC, SE])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(mock_handle.dtr());
        assert!(!mock_handle.rts());

        server.shutdown().await;
        let _ = handle.shutdown().await;
        let _ = engine_task.await;
    }
}
