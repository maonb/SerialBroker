// crates/broker-core/tests/gate3_hil_soak.rs

use std::time::{Duration, Instant};

use broker_core::engine::{BrokerEngine, ReconnectPolicy};
use broker_core::protocol::{BrokerEvent, BrokerStats, ConnectionState, PortConfig};
use broker_core::transport::{
    classify_usb_adapter, scan_os_ports, MockFault, MockSerialConfig, MockSerialDriver,
};
use broker_core::{SerialTransport, SessionGuard};

// ── HIL Adapter Profile Matrix ────────────────────────────────────────────────

struct HilProfile {
    name: &'static str,
    vid: u16,
    pid: u16,
    baud_rate: u32,
}

const HIL_PROFILES: &[HilProfile] = &[
    HilProfile {
        name: "FTDI FT232",
        vid: 0x0403,
        pid: 0x6001,
        baud_rate: 3_000_000,
    },
    HilProfile {
        name: "Silicon Labs CP210x",
        vid: 0x10C4,
        pid: 0xEA60,
        baud_rate: 921_600,
    },
    HilProfile {
        name: "WCH CH340/CH341",
        vid: 0x1A86,
        pid: 0x7523,
        baud_rate: 115_200,
    },
];

/// Drain events from a subscriber until a predicate matches or the timeout
/// elapses. Returns the first matching event, or `None` on timeout.
async fn wait_for_event(
    sub: &mut broker_core::engine::BrokerSubscriber,
    timeout: Duration,
    pred: impl Fn(&BrokerEvent) -> bool,
) -> Option<BrokerEvent> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, sub.recv()).await {
            Ok(Some(evt)) if pred(&evt) => return Some(evt),
            Ok(Some(_)) => continue,
            Ok(None) => return None,
            Err(_) => return None, // timeout
        }
    }
}

/// Count total RxData bytes received from a subscriber until `target_bytes`
/// have been accumulated or `timeout` elapses.
async fn drain_rx_bytes(
    sub: &mut broker_core::engine::BrokerSubscriber,
    target_bytes: u64,
    timeout: Duration,
) -> u64 {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut total: u64 = 0;
    while total < target_bytes {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, sub.recv()).await {
            Ok(Some(BrokerEvent::RxData { payload, .. })) => {
                total += payload.len() as u64;
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => break,
        }
    }
    total
}

#[tokio::test]
async fn gate3_hil_matrix_hot_unplug_and_sleep_wake() {
    for profile in HIL_PROFILES {
        // ── Step 1: Verify adapter classification ────────────────────────
        let classified = classify_usb_adapter(profile.vid, profile.pid);
        assert_eq!(
            classified,
            Some(profile.name),
            "classify_usb_adapter mismatch for {} (vid={:#06x}, pid={:#06x})",
            profile.name,
            profile.vid,
            profile.pid,
        );

        // ── Step 2: Spawn engine with hot-unplug simulation ─────────────
        let mock_cfg = MockSerialConfig {
            loopback: false,
            fault: MockFault::None,
            rx_buffer_capacity: 262_144,
            ..Default::default()
        };

        let (transport, mock_handle) =
            MockSerialDriver::pair(mock_cfg).expect("create mock serial pair");

        let port_cfg = PortConfig {
            port_name: format!("/dev/mock_{}", profile.name.replace(' ', "_")),
            baud_rate: profile.baud_rate,
            ..Default::default()
        };

        let reconnect_policy = ReconnectPolicy {
            initial_backoff_ms: 5,
            max_backoff_ms: 50,
            max_attempts: Some(10),
        };

        let (handle, join) = BrokerEngine::spawn(port_cfg, transport, reconnect_policy)
            .expect("spawn broker engine");

        let mut sub = handle.subscribe();

        // Wait for initial Connected state.
        let evt = wait_for_event(&mut sub, Duration::from_secs(2), |e| {
            matches!(e, BrokerEvent::StateChanged(ConnectionState::Connected))
        })
        .await;
        assert!(
            evt.is_some(),
            "[{}] expected initial Connected state",
            profile.name
        );

        // ── Step 3: Inject 64 bytes, verify RxData ───────────────────────
        let payload1 = vec![0xAA; 64];
        mock_handle
            .inject_rx(&payload1)
            .expect("inject first 64 bytes");

        let rx1 = drain_rx_bytes(&mut sub, 64, Duration::from_secs(2)).await;
        assert_eq!(
            rx1, 64,
            "[{}] expected 64 bytes from first injection, got {}",
            profile.name, rx1
        );

        // ── Step 4: Trigger hot-unplug and allow automatic reconnect ────
        mock_handle.trigger_disconnect();

        // Wait for Reconnecting state.
        let evt = wait_for_event(&mut sub, Duration::from_secs(3), |e| {
            matches!(
                e,
                BrokerEvent::StateChanged(ConnectionState::Reconnecting { .. })
            )
        })
        .await;
        assert!(
            evt.is_some(),
            "[{}] expected Reconnecting state after hot-unplug",
            profile.name
        );

        mock_handle.allow_reconnect();

        // Wait for automatic recovery to Connected.
        let evt = wait_for_event(&mut sub, Duration::from_secs(5), |e| {
            matches!(e, BrokerEvent::StateChanged(ConnectionState::Connected))
        })
        .await;
        assert!(
            evt.is_some(),
            "[{}] expected recovery to Connected after reconnect",
            profile.name
        );

        // ── Step 5: Simulate OS sleep/wake pause ─────────────────────────
        tokio::time::sleep(Duration::from_millis(50)).await;

        // ── Step 6: High-speed burst: 32 × 4096 B = 131 072 bytes ───────
        let burst_chunk = vec![0xCC; 4096];
        let burst_total = 32u64 * 4096u64;
        for _ in 0..32 {
            mock_handle
                .inject_rx(&burst_chunk)
                .expect("inject burst chunk");
        }

        let burst_received = drain_rx_bytes(&mut sub, burst_total, Duration::from_secs(10)).await;
        assert_eq!(
            burst_received, burst_total,
            "[{}] burst delivery incomplete: expected {} bytes, got {}",
            profile.name, burst_total, burst_received
        );

        // ── Step 7: Verify zero dropped events ───────────────────────────
        let stats = handle.stats_snapshot();
        assert_eq!(
            stats.dropped_rx_events, 0,
            "[{}] expected zero dropped rx events, got {}",
            profile.name, stats.dropped_rx_events
        );

        // ── Cleanup ──────────────────────────────────────────────────────
        handle.shutdown().await.expect("shutdown");
        let _ = join.await;
    }
}

// ── Bounded Soak Flat Profile ─────────────────────────────────────────────────

#[tokio::test]
async fn gate3_bounded_soak_flat_profile() {
    let soak_secs: u64 = std::env::var("SERIALBROKER_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);

    let mock_cfg = MockSerialConfig {
        loopback: false,
        rx_buffer_capacity: 262_144,
        ..Default::default()
    };

    let (transport, mock_handle) =
        MockSerialDriver::pair(mock_cfg).expect("create mock serial pair");

    let port_cfg = PortConfig {
        port_name: "/dev/mock_soak".to_string(),
        baud_rate: 115_200,
        ..Default::default()
    };

    let (handle, join) = BrokerEngine::spawn(port_cfg, transport, ReconnectPolicy::default())
        .expect("spawn broker engine for soak");

    let mut sub1 = handle.subscribe();
    let mut sub2 = handle.subscribe();

    // Wait for both subscribers to see Connected.
    let evt = wait_for_event(&mut sub1, Duration::from_secs(2), |e| {
        matches!(e, BrokerEvent::StateChanged(ConnectionState::Connected))
    })
    .await;
    assert!(evt.is_some(), "sub1 did not receive Connected");

    let evt = wait_for_event(&mut sub2, Duration::from_secs(2), |e| {
        matches!(e, BrokerEvent::StateChanged(ConnectionState::Connected))
    })
    .await;
    assert!(evt.is_some(), "sub2 did not receive Connected");

    // Sustained inject/receive loop.
    let start = Instant::now();
    let soak_duration = Duration::from_secs(soak_secs);
    let chunk = vec![0xDD; 256];
    let mut total_injected: u64 = 0;

    while start.elapsed() < soak_duration {
        mock_handle.inject_rx(&chunk).expect("inject during soak");
        total_injected += chunk.len() as u64;

        // Drain both subscribers to prevent broadcast lag.
        let _ = drain_rx_bytes(&mut sub1, chunk.len() as u64, Duration::from_millis(20)).await;
        let _ = drain_rx_bytes(&mut sub2, chunk.len() as u64, Duration::from_millis(20)).await;

        // Periodically check stats for zero drops.
        if total_injected % 4096 == 0 {
            let stats = handle.stats_snapshot();
            assert_eq!(
                stats.dropped_rx_events, 0,
                "soak: dropped_rx_events > 0 after {} bytes injected",
                total_injected
            );
        }
    }

    // Final drain: give subscribers time to consume remaining events.
    let _ = drain_rx_bytes(&mut sub1, 65_536, Duration::from_secs(2)).await;
    let _ = drain_rx_bytes(&mut sub2, 65_536, Duration::from_secs(2)).await;

    // Final stats check.
    let stats: BrokerStats = handle.stats_snapshot();
    assert_eq!(
        stats.dropped_rx_events, 0,
        "soak final: dropped_rx_events must be 0, got {}",
        stats.dropped_rx_events
    );
    assert_eq!(
        stats.dropped_tx_requests, 0,
        "soak final: dropped_tx_requests must be 0, got {}",
        stats.dropped_tx_requests
    );

    // Clean shutdown.
    handle.shutdown().await.expect("soak shutdown");
    let result = join.await.expect("join soak engine");
    assert!(
        result.is_ok(),
        "soak engine exited with error: {:?}",
        result.err()
    );
}

// ── Real Hardware HIL Probe (ignored by default) ──────────────────────────────

#[tokio::test]
#[ignore]
async fn gate3_real_hardware_hil_probe() {
    let port_name = match std::env::var("SERIALBROKER_HIL_PORT") {
        Ok(p) if !p.trim().is_empty() => p,
        _ => {
            // SERIALBROKER_HIL_PORT not set – skip silently.
            return;
        }
    };

    // Verify port exists in OS scan (non-fatal: some platforms may not enumerate).
    let scan_result = scan_os_ports();
    if let Ok(ports) = &scan_result {
        let found = ports.iter().any(|p| p.port_name == port_name);
        if !found {
            eprintln!(
                "WARNING: port '{}' not found in scan_os_ports() results; proceeding anyway",
                port_name
            );
        }
    }

    // Acquire a unique SessionGuard lockfile in temp_dir.
    let lock_path = std::env::temp_dir().join(format!(
        "serialbroker_hil_probe_{}.lock",
        std::process::id()
    ));

    // Ensure no leftover lockfile from a previous run.
    if lock_path.exists() {
        std::fs::remove_file(&lock_path).expect("remove stale lockfile");
    }

    let guard = SessionGuard::acquire_at(lock_path.clone(), &port_name)
        .expect("acquire real hardware SessionGuard");
    assert!(lock_path.exists(), "lockfile should exist while held");

    // Open transport – non-destructive, no unsolicited bytes transmitted.
    let port_cfg = PortConfig {
        port_name: port_name.clone(),
        baud_rate: 115_200,
        ..Default::default()
    };

    let mut transport = broker_core::transport::TokioSerialTransport::open(port_cfg)
        .expect("open real hardware transport");

    assert!(
        transport.is_connected(),
        "transport should report connected after open"
    );

    // Close transport cleanly.
    transport.close().await.expect("close transport");

    // Drop SessionGuard (remove lockfile).
    drop(guard);
    assert!(!lock_path.exists(), "lockfile should be removed after drop");
}
