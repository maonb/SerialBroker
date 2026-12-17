# SerialBroker Engineering Progress

## Team & Governance Setup
- **Workflow**: 3-person `serialbroker-team` ([SKILL.md](./.agents/skills/serialbroker-team/SKILL.md))
  - **Orchestrator, Architect & Reviewer**: Antigravity / Claude Code
  - **Implementer A (`Worker Core`)**: `claude_worker` Stream #1
  - **Implementer B (`Worker App & QA`)**: `claude_worker` Stream #2
- **Always-On Rules**: [AGENTS.md](./AGENTS.md) (symlinked to [CLAUDE.md](./CLAUDE.md) and `.agents/rules/serialbroker.md`)

---

## Gate 1 — Contract Freeze (Phase 1, Weeks 1–2): **PASSED**

### Deliverables
- **Wave 1.0 (Orchestrator)**:
  - Cargo workspace ([Cargo.toml](./Cargo.toml)) with `crates/broker-core`, `crates/broker-cli`, `crates/broker-gui`
  - Frozen v1.0 contract (`CONTRACT_VERSION = "1.0.0"`) in [protocol.rs](./crates/broker-core/src/protocol.rs)
  - Async transport abstraction (`SerialTransport`) in [transport/mod.rs](./crates/broker-core/src/transport/mod.rs)
- **Wave 1.1 (Parallel Workers)**:
  - `Worker Core`: [mock.rs](./crates/broker-core/src/transport/mock.rs) and [deny.toml](./deny.toml)
  - `Worker App & QA`: [crates/broker-cli/src/main.rs](./crates/broker-cli/src/main.rs) and [.github/workflows/ci.yml](./.github/workflows/ci.yml)

---

## Gate 2 — Performance & Safety Sign-off (Phase 2, Weeks 3–4): **PASSED**

### Deliverables
- **Wave 2.0–2.2**:
  - `Worker Core`: [engine.rs](./crates/broker-core/src/engine.rs), [framing.rs](./crates/broker-core/src/framing.rs), [platform/mod.rs](./crates/broker-core/src/platform/mod.rs), [gate2_performance.rs](./crates/broker-core/tests/gate2_performance.rs)
  - `Worker App & QA`: [serial.rs](./crates/broker-core/src/transport/serial.rs), [unix.rs](./crates/broker-core/src/platform/unix.rs), [windows.rs](./crates/broker-core/src/platform/windows.rs), [crates/broker-tui/src/main.rs](./crates/broker-tui/src/main.rs), [gate2_chaos.rs](./crates/broker-core/tests/gate2_chaos.rs), and CLI wiring in [crates/broker-cli/src/main.rs](./crates/broker-cli/src/main.rs)

### Gate 2 Metrics
- 5 concurrent readers: **407.45 Mbps** sustained (`>= 3.0 Mbps`), **65 µs** p99 fan-out latency (`< 2,000 µs`).
- Slow-reader isolation: fast readers **389.64 Mbps**, **82 µs** p99; throttled reader observed `BackpressureDropped`.
- `SIGKILL` chaos recovery: `4/4` passed (`0` orphan resources/locks on next launch).

---

## Gate 3 — Feature Freeze & HIL Pass (Phase 3, Weeks 5–6): **PASSED**

### Deliverables
- **Wave 3.0 (Orchestrator)**:
  - Added `eframe`/`egui` `0.31`, `tracing`/`tracing-subscriber`, `tokio` `net` feature in [Cargo.toml](./Cargo.toml), updated [deny.toml](./deny.toml) (`CC0-1.0`, `Unicode-DFS-2016`), and added OS-isolated `check_serial_permissions()` in `platform/`.
- **Wave 3.1 (Parallel Workers)**:
  - `Worker Core`: [ipc.rs](./crates/broker-core/src/transport/ipc.rs) (`IpcServer` with strict `127.0.0.1` TCP loopback, `0o700` Unix socket permissions, constant-time session token `AUTH <token>`, `read_only` enforcement, bounded `4096 B` buffers) and [diagnostics.rs](./crates/broker-core/src/diagnostics.rs) (`run_diagnostics`, `redact_sensitive_line`, `export_diagnostic_bundle`).
  - `Worker App & QA`: [scanner.rs](./crates/broker-core/src/transport/scanner.rs) (`scan_os_ports` resolving Linux `/dev/serial/by-id/*`, macOS `/dev/cu.*`, Windows `COMx`, and USB adapter classification for FTDI/CP210x/CH340/PL2032/PL2303) and [crates/broker-gui/src/main.rs](./crates/broker-gui/src/main.rs) (`eframe`/`egui` app with `30–60 FPS` throttled rendering, OS port scanner, runtime virtual port add/remove, Raw/Hex/ASCII + filter bounded 1000-entry log viewer, and diagnostic bundle export).
- **Wave 3.2 (Parallel Workers + Orchestrator Integration)**:
  - Orchestrator wired `AddVirtualPort`/`RemoveVirtualPort` + `tracing` into [engine.rs](./crates/broker-core/src/engine.rs) and `BrokerSubscriber::try_recv()`.
  - `Worker Core`: [gate3_security_ipc.rs](./crates/broker-core/tests/gate3_security_ipc.rs)
  - `Worker App & QA`: [gate3_hil_soak.rs](./crates/broker-core/tests/gate3_hil_soak.rs) and `doctor --export-bundle` + `scan_os_ports()` + `tracing_subscriber` in [crates/broker-cli/src/main.rs](./crates/broker-cli/src/main.rs)

### Gate 3 Verification Summary
- `gate_check.sh`: **PASS** (`Core UI Isolation`, `Bounded Channels & Platform Isolation`, `Local-Only Bind`, `cargo fmt --check`, `cargo clippy` 0 warnings).
- `cargo test --workspace`: **147 passed, 0 failed** (`1` `#[ignore]` hardware probe):
  - `broker-core` lib: `103 passed`
  - `gate2_chaos`: `4 passed`
  - `gate2_performance`: `2 passed`
  - `gate3_hil_soak`: `2 passed` (FTDI FT232 / CP210x / CH340 hot-unplug + sleep/wake + burst matrix, plus bounded soak harness configurable via `SERIALBROKER_SOAK_SECS=86400` for 24h lab soak)
  - `gate3_security_ipc`: `5 passed` (`127.0.0.1` loopback, `read_only`, token auth, `0o700` Unix socket + cleanup, bundle redaction)
  - `broker-cli`: `18 passed`
  - `broker-gui`: `10 passed` (headless `egui::Context::run`, FPS clamp `30..=60`, bounded log & formatters)
  - `broker-tui`: `3 passed`
- **Real Hardware HIL Probe**: `SERIALBROKER_HIL_PORT=/dev/ttyUSB0` (WCH CH340 `1a86:7523` at `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`) -> **1 passed** (non-destructive open/is_connected/close + clean `SessionGuard` teardown).
  - *Note*: Multi-OS 24-hour physical lab soak (`FTDI FT232`, `CP210x`, `CH340` on Windows/macOS/Linux) uses `gate3_hil_soak` with `SERIALBROKER_SOAK_SECS=86400` in target lab VMs/hosts.
- Release footprint: `target/release/broker-cli` = **2,073,336 bytes (~1.98 MiB)** (`< 5 MB` KPI).

---

## Next Up — Phase 4 (Wave 4.1)
- `Worker Core`: Packaging & signing pipelines for Linux (`.deb`, `AppImage`, `musl`, `udev` template), macOS (Universal + notarization), and Windows (`.msi` WiX + Authenticode).
- `Worker App & QA`: User Manual, Troubleshooting Runbook, ADRs, `com0com` Windows guide, and Licensing Notice.
