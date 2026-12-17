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
- **Wave 2.0 (Orchestrator)**:
  - Added `crates/broker-tui` member and size-optimized `[profile.release]` (`lto = "thin"`, `strip = true`, `codegen-units = 1`) in [Cargo.toml](./Cargo.toml)
  - Updated [crates/broker-core/Cargo.toml](./crates/broker-core/Cargo.toml) (`tokio-serial`, Unix-only `libc`; zero UI deps) and [deny.toml](./deny.toml) (`MPL-2.0` for `serialport`)
  - Created Windows platform helper [windows.rs](./crates/broker-core/src/platform/windows.rs)
- **Wave 2.1 (Parallel Workers)**:
  - `Worker Core`: [framing.rs](./crates/broker-core/src/framing.rs) (`Raw`, `Line`, `COBS`, `LengthPrefix` + `FrameDecoder::encode_frame`) and [platform/mod.rs](./crates/broker-core/src/platform/mod.rs) (`SessionGuard` RAII + stale lock/resource cleanup)
  - `Worker App & QA`: [serial.rs](./crates/broker-core/src/transport/serial.rs) (`TokioSerialTransport` + `list_available_ports`) and [unix.rs](./crates/broker-core/src/platform/unix.rs) (`libc::kill(pid, 0)` + `TermiosSnapshot`)
- **Wave 2.2 (Parallel Workers + Architect Integration)**:
  - `Worker Core`: [engine.rs](./crates/broker-core/src/engine.rs) (`BrokerEngine`, `BrokerHandle`, `BrokerSubscriber`, `ReconnectPolicy` exponential backoff, zero-copy `bytes::Bytes` fan-out) and [gate2_performance.rs](./crates/broker-core/tests/gate2_performance.rs)
  - `Worker App & QA`: [crates/broker-tui/src/main.rs](./crates/broker-tui/src/main.rs) (`ratatui` 4-panel dashboard with bounded 500-line log ring buffer), [gate2_chaos.rs](./crates/broker-core/tests/gate2_chaos.rs) (`SIGKILL` recovery chaos tests), and updated [crates/broker-cli/src/main.rs](./crates/broker-cli/src/main.rs) (`BrokerEngine` + `SessionGuard` + `list-ports` + `doctor`)

### Gate 2 Verification Summary
- `gate_check.sh`: **PASS** (`Core UI Isolation`, `Bounded Channels & Platform Isolation`, `Local-Only Bind`, `cargo fmt --check`, `cargo clippy` 0 warnings)
- `cargo test --workspace`: **98 passed, 0 failed**
  - `broker-core` lib: `73 passed`
  - `broker-core` `gate2_chaos`: `4 passed` (including real `SIGKILL` recovery with `0` orphan resources)
  - `broker-core` `gate2_performance`: `2 passed`
    - 5 concurrent readers: **407.45 Mbps** sustained (`>= 3.0 Mbps`), **65 µs** p99 fan-out latency (`< 2,000 µs`)
    - Slow-reader isolation: fast readers **389.64 Mbps**, **82 µs** p99 while throttled reader observed `BackpressureDropped` without stalling fast readers
  - `broker-cli`: `16 passed`
  - `broker-tui`: `3 passed` (including `ratatui::backend::TestBackend` 4-panel render)
- Release footprint: `target/release/broker-cli` = **1,280,120 bytes (~1.22 MiB)** (`< 5 MB` KPI)
- CLI runtime checks: `list-ports` (33 ports discovered including `/dev/ttyUSB0`), `doctor` (`cache dir` writable, `session.lock` absent), `up --port mock0 --baud 115200 --mock` (`36 bytes` loopback).

---

## Next Up — Phase 3 (Wave 3.1)
- `Worker Core`: Local IPC security (`0700` Unix socket, strict `127.0.0.1` TCP, optional session token), `tracing` structured logging, and `broker doctor` diagnostic bundle export.
- `Worker App & QA`: `broker-gui` (`egui`/`eframe`) with OS-aware port scanner (`/dev/serial/by-id/*`, `/dev/cu.*`, `COMx`), runtime virtual port add/remove, and `30–60 FPS` throttled rendering.
