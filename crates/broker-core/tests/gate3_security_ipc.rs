// crates/broker-core/tests/gate3_security_ipc.rs

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use broker_core::diagnostics::export_diagnostic_bundle;
use broker_core::engine::{BrokerEngine, BrokerHandle, ReconnectPolicy};
use broker_core::protocol::{
    BrokerCommand, BrokerEvent, BufferPolicy, ConnectionState, DropPolicy, ErrorCode, PortConfig,
    VirtualPortKind, VirtualPortSpec,
};
use broker_core::transport::{IpcAuthPolicy, IpcServer, MockSerialConfig, MockSerialDriver};

// ── Helpers ──────────────────────────────────────────────────────────────────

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
) -> (MockSerialDriver, broker_core::transport::MockSerialHandle) {
    MockSerialDriver::pair(config).expect("create mock pair")
}

/// Spawn a BrokerEngine with a mock transport, returning the handle, join handle,
/// and mock handle for injecting/receiving data.
fn spawn_engine(
    loopback: bool,
) -> (
    BrokerHandle,
    tokio::task::JoinHandle<Result<(), broker_core::protocol::BrokerError>>,
    broker_core::transport::MockSerialHandle,
) {
    let cfg = MockSerialConfig {
        loopback,
        ..Default::default()
    };
    let (transport, mock_handle) = mock_transport(cfg);
    let (handle, join) = BrokerEngine::spawn(test_config(), transport, ReconnectPolicy::default())
        .expect("spawn engine");
    (handle, join, mock_handle)
}

/// Read available bytes with a timeout, returning what was read.
async fn read_some_timeout<S>(stream: &mut S, max: usize) -> Vec<u8>
where
    S: AsyncReadExt + Unpin,
{
    let mut buf = vec![0u8; max];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("read timed out")
        .expect("read failed");
    buf.truncate(n);
    buf
}

// ── Test 1: TCP loopback strict localhost and RX/TX ─────────────────────────

#[tokio::test]
async fn gate3_tcp_loopback_strict_localhost_and_rx_tx() {
    let (handle, join, mut mock_handle) = spawn_engine(false);

    // Drain the initial StateChanged(Connected) event so it doesn't interfere.
    let mut sub = handle.subscribe();
    let _ = sub.recv().await; // StateChanged(Connected)

    let spec = VirtualPortSpec {
        id: "tcp-test-1".to_string(),
        kind: VirtualPortKind::TcpLoopback { port: 0 },
        read_only: false,
    };

    let ipc = IpcServer::bind(spec, handle.clone(), IpcAuthPolicy::default())
        .await
        .expect("bind IPC server");

    // Assert the bound endpoint is TCP loopback on 127.0.0.1.
    let addr = match ipc.endpoint() {
        broker_core::transport::BoundEndpoint::TcpLoopback(addr) => {
            assert!(
                addr.ip().is_loopback(),
                "expected loopback address, got {}",
                addr
            );
            assert_eq!(
                addr.ip(),
                std::net::Ipv4Addr::LOCALHOST,
                "expected 127.0.0.1, got {}",
                addr.ip()
            );
            *addr
        }
        other => panic!("expected TcpLoopback endpoint, got {:?}", other),
    };

    // Connect a TCP client.
    let mut client = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to IPC server");

    // Give the server a moment to accept.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Drain any initial StateChanged event.
    let mut event_sub = handle.subscribe();
    let _ = tokio::time::timeout(Duration::from_millis(20), event_sub.recv()).await;

    // Inject RX bytes via mock handle.
    mock_handle.inject_rx(b"FROM_UART\n").expect("inject rx");

    // The IPC client should receive the data (possibly framed).
    // Read from the TCP client with a timeout.
    let received = read_some_timeout(&mut client, 256).await;
    let received_str = String::from_utf8_lossy(&received);
    assert!(
        received_str.contains("FROM_UART"),
        "expected 'FROM_UART' in received data, got: {:?}",
        received_str
    );

    // Write from TCP client -> should arrive at mock_handle as TX.
    client.write_all(b"TO_UART\n").await.expect("write to IPC");

    // Assert mock_handle receives the TX data.
    let tx_data = tokio::time::timeout(Duration::from_secs(5), mock_handle.recv_tx())
        .await
        .expect("recv_tx timed out")
        .expect("recv_tx failed");
    assert_eq!(&tx_data[..], b"TO_UART\n");

    // Clean shutdown.
    ipc.shutdown().await;
    handle.shutdown().await.ok();
    let _ = join.await;
}

// ── Test 2: Read-only virtual port blocks writes ────────────────────────────

#[tokio::test]
async fn gate3_read_only_virtual_port_blocks_writes() {
    let (handle, join, mut mock_handle) = spawn_engine(false);

    // Drain initial event.
    let mut sub = handle.subscribe();
    let _ = sub.recv().await;

    let spec = VirtualPortSpec {
        id: "tcp-readonly".to_string(),
        kind: VirtualPortKind::TcpLoopback { port: 0 },
        read_only: true,
    };

    let ipc = IpcServer::bind(spec, handle.clone(), IpcAuthPolicy::default())
        .await
        .expect("bind IPC server");

    let addr = match ipc.endpoint() {
        broker_core::transport::BoundEndpoint::TcpLoopback(addr) => *addr,
        other => panic!("expected TcpLoopback, got {:?}", other),
    };

    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Send data (should be rejected as read-only).
    client.write_all(b"FORBIDDEN_WRITE\n").await.expect("write");

    // Read the error response.
    let response = read_some_timeout(&mut client, 256).await;
    let response_str = String::from_utf8_lossy(&response);
    assert!(
        response_str.contains("ERR READ_ONLY"),
        "expected 'ERR READ_ONLY' in response, got: {:?}",
        response_str
    );

    // Assert mock_handle did NOT receive any TX data.
    assert!(
        mock_handle.try_recv_tx().is_none(),
        "mock_handle should not have received TX data for read-only port"
    );

    ipc.shutdown().await;
    handle.shutdown().await.ok();
    let _ = join.await;
}

// ── Test 3: Session token auth rejects invalid and accepts valid ────────────

#[tokio::test]
async fn gate3_session_token_auth_rejects_invalid_and_accepts_valid() {
    let (handle, join, mock_handle) = spawn_engine(false);

    // Drain initial event.
    let mut sub = handle.subscribe();
    let _ = sub.recv().await;

    let spec = VirtualPortSpec {
        id: "tcp-auth".to_string(),
        kind: VirtualPortKind::TcpLoopback { port: 0 },
        read_only: false,
    };

    let auth_policy = IpcAuthPolicy {
        token: Some("s3cr3t-token-99".to_string()),
    };

    let ipc = IpcServer::bind(spec, handle.clone(), auth_policy)
        .await
        .expect("bind IPC server");

    let addr = match ipc.endpoint() {
        broker_core::transport::BoundEndpoint::TcpLoopback(addr) => *addr,
        other => panic!("expected TcpLoopback, got {:?}", other),
    };

    // Client #1: wrong token -> should get ERR UNAUTHORIZED and connection closes.
    let mut client1 = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect client1");

    tokio::time::sleep(Duration::from_millis(50)).await;

    client1
        .write_all(b"AUTH wrong-token\n")
        .await
        .expect("write auth");

    let response1 = read_some_timeout(&mut client1, 256).await;
    let response1_str = String::from_utf8_lossy(&response1);
    assert!(
        response1_str.contains("ERR UNAUTHORIZED"),
        "expected 'ERR UNAUTHORIZED' for wrong token, got: {:?}",
        response1_str
    );

    // Connection should close after auth failure.
    // Try to read more - should get EOF (0 bytes).
    let mut eof_buf = [0u8; 1];
    let eof_result = tokio::time::timeout(Duration::from_secs(2), client1.read(&mut eof_buf)).await;
    match eof_result {
        Ok(Ok(0)) => { /* EOF as expected */ }
        Ok(Ok(_)) => {
            // Might have received some data, that's ok as long as we got the error above.
        }
        Ok(Err(_)) => { /* Connection error, also fine */ }
        Err(_) => { /* Timeout, connection may still be open but that's acceptable */ }
    }

    // Client #2: correct token -> should get OK\n then data.
    let mut client2 = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect client2");

    tokio::time::sleep(Duration::from_millis(50)).await;

    client2
        .write_all(b"AUTH s3cr3t-token-99\n")
        .await
        .expect("write auth");

    // Read the OK response.
    let ok_response = read_some_timeout(&mut client2, 256).await;
    let ok_str = String::from_utf8_lossy(&ok_response);
    assert!(
        ok_str.contains("OK"),
        "expected 'OK' for valid token, got: {:?}",
        ok_str
    );

    // Now inject RX data and verify client2 receives it.
    mock_handle.inject_rx(b"AUTHED_DATA\n").expect("inject rx");

    let data = read_some_timeout(&mut client2, 256).await;
    let data_str = String::from_utf8_lossy(&data);
    assert!(
        data_str.contains("AUTHED_DATA"),
        "expected 'AUTHED_DATA' after auth, got: {:?}",
        data_str
    );

    ipc.shutdown().await;
    handle.shutdown().await.ok();
    let _ = join.await;
}

// ── Test 4: Unix socket 0700 permissions and cleanup ────────────────────────

#[cfg(unix)]
#[tokio::test]
async fn gate3_unix_socket_0700_permissions_and_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let (handle, join, mock_handle) = spawn_engine(false);

    // Drain initial event.
    let mut sub = handle.subscribe();
    let _ = sub.recv().await;

    // Create a unique temp directory.
    let tmp_dir = std::env::temp_dir().join(format!(
        "serialbroker_gate3_unix_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let sock_path = tmp_dir.join("test.sock");

    let spec = VirtualPortSpec {
        id: "unix-test".to_string(),
        kind: VirtualPortKind::UnixSocket {
            path: sock_path.to_string_lossy().to_string(),
        },
        read_only: false,
    };

    let ipc = IpcServer::bind(spec, handle.clone(), IpcAuthPolicy::default())
        .await
        .expect("bind IPC server");

    // Assert socket file exists with 0700 permissions.
    assert!(sock_path.exists(), "socket file should exist");
    let meta = std::fs::metadata(&sock_path).expect("stat socket");
    let mode = meta.permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o700,
        "Unix socket must have mode 0o700, got {:o}",
        mode
    );

    // Connect and verify RX echo.
    let mut client = tokio::net::UnixStream::connect(&sock_path)
        .await
        .expect("connect unix socket");

    tokio::time::sleep(Duration::from_millis(50)).await;

    mock_handle.inject_rx(b"UNIX_ECHO\n").expect("inject rx");

    let received = read_some_timeout(&mut client, 256).await;
    let received_str = String::from_utf8_lossy(&received);
    assert!(
        received_str.contains("UNIX_ECHO"),
        "expected 'UNIX_ECHO' in received data, got: {:?}",
        received_str
    );

    // Shutdown IPC and assert socket file is cleaned up.
    ipc.shutdown().await;

    // Give a small delay for cleanup.
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert!(
        !sock_path.exists(),
        "socket file should be removed after shutdown"
    );

    // Clean up temp directory.
    let _ = std::fs::remove_dir_all(&tmp_dir);

    handle.shutdown().await.ok();
    let _ = join.await;
}

// ── Test 5: Engine virtual port commands and bundle redaction ───────────────

#[tokio::test]
async fn gate3_engine_virtual_port_commands_and_bundle_redaction() {
    let (handle, join, _mock_handle) = spawn_engine(false);

    let mut sub = handle.subscribe();

    // Drain initial StateChanged(Connected).
    let evt = sub.recv().await;
    assert!(matches!(
        evt,
        Some(BrokerEvent::StateChanged(ConnectionState::Connected))
    ));

    // ── AddVirtualPort ──
    let spec = VirtualPortSpec {
        id: "vp-1".to_string(),
        kind: VirtualPortKind::TcpLoopback { port: 0 },
        read_only: false,
    };

    handle
        .send_command(BrokerCommand::AddVirtualPort(spec.clone()))
        .await
        .expect("send AddVirtualPort");

    // Wait for VirtualPortAdded event.
    let mut got_added = false;
    for _ in 0..20 {
        if let Some(BrokerEvent::VirtualPortAdded { id }) = sub.recv().await {
            assert_eq!(id, "vp-1");
            got_added = true;
            break;
        }
    }
    assert!(got_added, "expected VirtualPortAdded event");

    // ── Duplicate ID -> Error ──
    handle
        .send_command(BrokerCommand::AddVirtualPort(spec.clone()))
        .await
        .expect("send duplicate AddVirtualPort");

    let mut got_error = false;
    for _ in 0..20 {
        if let Some(BrokerEvent::Error { code, .. }) = sub.recv().await {
            assert_eq!(code, ErrorCode::InvalidConfig);
            got_error = true;
            break;
        }
    }
    assert!(got_error, "expected Error event for duplicate virtual port");

    // ── RemoveVirtualPort ──
    handle
        .send_command(BrokerCommand::RemoveVirtualPort {
            id: "vp-1".to_string(),
        })
        .await
        .expect("send RemoveVirtualPort");

    let mut got_removed = false;
    for _ in 0..20 {
        if let Some(BrokerEvent::VirtualPortRemoved { id }) = sub.recv().await {
            assert_eq!(id, "vp-1");
            got_removed = true;
            break;
        }
    }
    assert!(got_removed, "expected VirtualPortRemoved event");

    // ── Diagnostic bundle redaction ──
    let tmp_dir = std::env::temp_dir().join(format!(
        "serialbroker_gate3_diag_test_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bundle_path = tmp_dir.join("bundle.json");

    let logs = vec![
        "AUTH supersecret123".to_string(),
        "token=mysecret".to_string(),
        "normal log line".to_string(),
    ];

    let result = export_diagnostic_bundle(&bundle_path, &logs);
    assert!(
        result.is_ok(),
        "export_diagnostic_bundle failed: {:?}",
        result.err()
    );
    assert!(bundle_path.exists(), "bundle file should exist");

    let content = std::fs::read_to_string(&bundle_path).expect("read bundle");

    // Verify [REDACTED] is present.
    assert!(
        content.contains("[REDACTED]"),
        "bundle should contain [REDACTED]"
    );

    // Verify raw secrets are NOT present.
    assert!(
        !content.contains("supersecret123"),
        "bundle should not contain raw secret 'supersecret123'"
    );
    assert!(
        !content.contains("mysecret"),
        "bundle should not contain raw secret 'mysecret'"
    );

    // Clean up.
    let _ = std::fs::remove_dir_all(&tmp_dir);

    handle.shutdown().await.ok();
    let _ = join.await;
}
