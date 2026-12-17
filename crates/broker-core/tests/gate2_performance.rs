//! Gate 2 performance tests for SerialBroker Worker Core Stream #1.
//!
//! Validates sustained throughput (≥ 3 Mbps) and fan-out latency (< 2 ms p99)
//! under concurrent reader load, and verifies slow-reader isolation.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use broker_core::engine::{BrokerEngine, ReconnectPolicy};
use broker_core::protocol::{BrokerEvent, BufferPolicy, DropPolicy, FramingMode, PortConfig};
use broker_core::transport::mock::{MockSerialConfig, MockSerialDriver};

/// Return current Unix timestamp in microseconds.
fn now_unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// Compute p99 from a sorted slice of u64 values.
fn p99(values: &[u64]) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let idx = ((values.len() as f64) * 0.99).ceil() as usize - 1;
    values[idx.min(values.len() - 1)]
}

/// Test 1: Sustained 3 Mbps with 5 concurrent readers, p99 fan-out latency < 2 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate2_sustained_3mbps_5_concurrent_readers_under_2ms_p99() {
    let chunk_size = 4096usize;
    let num_frames = 1024usize;
    let expected_bytes = chunk_size * num_frames; // 4_194_304

    // Configure mock serial driver with enough RX buffer to avoid pre-engine drops.
    let mock_cfg = MockSerialConfig {
        loopback: false,
        simulate_baudrate: false,
        rx_buffer_capacity: 8 * 1024 * 1024,
        tx_channel_capacity: 256,
        max_chunk_bytes: 4096,
        drop_policy: DropPolicy::DropOldest,
        ..MockSerialConfig::default()
    };

    let (driver, mock_handle) =
        MockSerialDriver::pair(mock_cfg).expect("failed to create mock serial pair");

    // Configure port.
    let port_cfg = PortConfig {
        port_name: "/dev/mock_gate2_perf".to_string(),
        baud_rate: 115_200,
        framing: FramingMode::Raw,
        buffers: BufferPolicy {
            rx_broadcast_capacity: 4096,
            tx_queue_capacity: 256,
            max_chunk_bytes: 4096,
            drop_policy: DropPolicy::DropOldest,
        },
        ..PortConfig::default()
    };

    // Spawn engine.
    let (handle, engine_task) = BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default())
        .expect("failed to spawn broker engine");

    // Subscribe 5 concurrent readers BEFORE injecting data.
    let mut subs = Vec::with_capacity(5);
    for _ in 0..5 {
        subs.push(handle.subscribe());
    }

    // Spawn 5 reader tasks. Each collects total bytes received and per-event latencies.
    let mut reader_handles = Vec::with_capacity(5);
    for mut sub in subs.drain(..) {
        let h = tokio::spawn(async move {
            let mut total_rx: usize = 0;
            let mut latencies: Vec<u64> = Vec::new();
            let start = Instant::now();

            while total_rx < expected_bytes {
                match sub.recv().await {
                    Some(BrokerEvent::RxData {
                        timestamp_us,
                        payload,
                        ..
                    }) => {
                        let latency = now_unix_us().saturating_sub(timestamp_us);
                        latencies.push(latency);
                        total_rx += payload.len();
                    }
                    Some(BrokerEvent::BackpressureDropped { .. }) => {
                        // Should not happen in this test, but handle gracefully.
                    }
                    Some(_) => {}
                    None => break,
                }
            }

            let elapsed = start.elapsed();
            (total_rx, latencies, elapsed)
        });
        reader_handles.push(h);
    }

    // Give readers a moment to start.
    tokio::task::yield_now().await;

    // Inject 1024 frames of 4096 bytes each.
    let chunk = vec![0xABu8; chunk_size];
    for _ in 0..num_frames {
        mock_handle.inject_rx(&chunk).expect("inject_rx failed");
    }

    // Await all readers.
    let mut all_latencies: Vec<u64> = Vec::new();
    let mut max_elapsed = Duration::ZERO;

    for rh in reader_handles {
        let (total_rx, latencies, elapsed) = rh.await.expect("reader task panicked");
        assert_eq!(
            total_rx, expected_bytes,
            "reader did not receive all expected bytes"
        );
        all_latencies.extend_from_slice(&latencies);
        if elapsed > max_elapsed {
            max_elapsed = elapsed;
        }
    }

    // Compute metrics.
    let elapsed_secs = max_elapsed.as_secs_f64();
    let throughput_mbps = if elapsed_secs > 0.0 {
        (expected_bytes as f64 * 8.0) / (elapsed_secs * 1_000_000.0)
    } else {
        f64::INFINITY
    };

    all_latencies.sort_unstable();
    let p99_latency = p99(&all_latencies);

    println!(
        "Gate 2 Perf: throughput={:.2} Mbps, p99_latency={} us, elapsed={:.4}s, samples={}",
        throughput_mbps,
        p99_latency,
        elapsed_secs,
        all_latencies.len()
    );

    // Assertions.
    assert!(
        throughput_mbps >= 3.0,
        "sustained throughput {:.2} Mbps < 3.0 Mbps",
        throughput_mbps
    );
    assert!(
        p99_latency < 2_000,
        "p99 fan-out latency {} us >= 2000 us (2 ms)",
        p99_latency
    );

    // Clean shutdown.
    handle.shutdown().await.expect("shutdown failed");
    let _ = engine_task.await;
}

/// Test 2: Slow reader isolation — fast readers unaffected by a lagging reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate2_slow_reader_isolation() {
    let chunk_size = 4096usize;
    let num_frames = 512usize;
    let expected_bytes = chunk_size * num_frames; // 2_097_152

    // Configure mock serial driver with enough RX buffer so only the slow subscriber lags.
    let mock_cfg = MockSerialConfig {
        loopback: false,
        simulate_baudrate: false,
        rx_buffer_capacity: 4 * 1024 * 1024,
        tx_channel_capacity: 256,
        max_chunk_bytes: 4096,
        drop_policy: DropPolicy::DropOldest,
        ..MockSerialConfig::default()
    };

    let (driver, mock_handle) =
        MockSerialDriver::pair(mock_cfg).expect("failed to create mock serial pair");

    // Configure port with bounded rx_broadcast_capacity = 256 so slow reader lags.
    let port_cfg = PortConfig {
        port_name: "/dev/mock_gate2_isolation".to_string(),
        baud_rate: 115_200,
        framing: FramingMode::Raw,
        buffers: BufferPolicy {
            rx_broadcast_capacity: 256,
            tx_queue_capacity: 256,
            max_chunk_bytes: 4096,
            drop_policy: DropPolicy::DropOldest,
        },
        ..PortConfig::default()
    };

    // Spawn engine.
    let (handle, engine_task) = BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default())
        .expect("failed to spawn broker engine");

    // Subscribe 5 concurrent readers BEFORE injecting data.
    let mut subs = Vec::with_capacity(5);
    for _ in 0..5 {
        subs.push(handle.subscribe());
    }

    // Readers #1–#4: drain at full speed.
    let mut fast_handles = Vec::with_capacity(4);
    for mut sub in subs.drain(..4) {
        let h = tokio::spawn(async move {
            let mut total_rx: usize = 0;
            let mut latencies: Vec<u64> = Vec::new();
            let start = Instant::now();

            while total_rx < expected_bytes {
                match sub.recv().await {
                    Some(BrokerEvent::RxData {
                        timestamp_us,
                        payload,
                        ..
                    }) => {
                        let latency = now_unix_us().saturating_sub(timestamp_us);
                        latencies.push(latency);
                        total_rx += payload.len();
                    }
                    Some(BrokerEvent::BackpressureDropped { dropped_count, .. }) => {
                        panic!("fast reader should not lag (dropped {dropped_count})");
                    }
                    Some(_) => {}
                    None => break,
                }
            }

            let elapsed = start.elapsed();
            (total_rx, latencies, elapsed)
        });
        fast_handles.push(h);
    }

    // Reader #5: slow reader that sleeps 5 ms per event (guaranteed to lag 256-slot channel).
    let mut slow_sub = subs.pop().expect("expected 5th subscriber");
    let slow_handle = tokio::spawn(async move {
        let mut total_rx: usize = 0;
        let mut saw_backpressure = false;

        loop {
            match slow_sub.recv().await {
                Some(BrokerEvent::RxData { payload, .. }) => {
                    total_rx += payload.len();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Some(BrokerEvent::BackpressureDropped { .. }) => {
                    saw_backpressure = true;
                }
                Some(_) => {}
                None => break,
            }
        }

        (total_rx, saw_backpressure)
    });

    // Give readers a moment to start.
    tokio::task::yield_now().await;

    // Inject 512 chunks in 16 bursts of 32 frames (1ms pause between bursts so fast
    // readers never overflow the 256-slot broadcast while slow reader lags far behind).
    let chunk = vec![0xCDu8; chunk_size];
    for idx in 0..num_frames {
        mock_handle.inject_rx(&chunk).expect("inject_rx failed");
        if (idx + 1) % 32 == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    // Await fast readers with a safety timeout.
    let mut all_fast_latencies: Vec<u64> = Vec::new();
    let mut max_fast_elapsed = Duration::ZERO;

    for fh in fast_handles {
        let (total_rx, latencies, elapsed) = tokio::time::timeout(Duration::from_secs(10), fh)
            .await
            .expect("fast reader timed out")
            .expect("fast reader task panicked");
        assert_eq!(
            total_rx, expected_bytes,
            "fast reader did not receive all expected bytes"
        );
        all_fast_latencies.extend_from_slice(&latencies);
        if elapsed > max_fast_elapsed {
            max_fast_elapsed = elapsed;
        }
    }

    // Compute fast reader metrics.
    let fast_elapsed_secs = max_fast_elapsed.as_secs_f64();
    let fast_throughput_mbps = if fast_elapsed_secs > 0.0 {
        (expected_bytes as f64 * 8.0) / (fast_elapsed_secs * 1_000_000.0)
    } else {
        f64::INFINITY
    };

    all_fast_latencies.sort_unstable();
    let fast_p99 = p99(&all_fast_latencies);

    println!(
        "Gate 2 Isolation: fast_throughput={:.2} Mbps, fast_p99={} us, elapsed={:.4}s",
        fast_throughput_mbps, fast_p99, fast_elapsed_secs
    );

    // Assert fast readers meet performance targets.
    assert!(
        fast_throughput_mbps >= 3.0,
        "fast reader throughput {:.2} Mbps < 3.0 Mbps",
        fast_throughput_mbps
    );
    assert!(
        fast_p99 < 2_000,
        "fast reader p99 latency {} us >= 2000 us",
        fast_p99
    );

    // Shutdown engine, await its exit, and drop handle so event_tx closes.
    handle.shutdown().await.expect("shutdown failed");
    let _ = engine_task.await;
    drop(handle);

    // Await slow reader with safety timeout.
    let (slow_total, slow_saw_bp) = tokio::time::timeout(Duration::from_secs(10), slow_handle)
        .await
        .expect("slow reader timed out")
        .expect("slow reader task panicked");

    println!(
        "Gate 2 Isolation: slow_reader received {} bytes, saw_backpressure={}",
        slow_total, slow_saw_bp
    );

    // Assert slow reader observed backpressure (lag).
    assert!(
        slow_saw_bp,
        "slow reader did not observe BackpressureDropped events"
    );
}
