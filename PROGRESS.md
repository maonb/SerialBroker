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
  - Frozen v1.0 contract (`CONTRACT_VERSION = "1.0.0"`) in [protocol.rs](./crates/broker-core/src/protocol.rs) (`BrokerCommand`, `BrokerEvent`, `PortConfig`, `BufferPolicy`, `FramingMode`, `DropPolicy`, `ErrorCode`, `BrokerError`)
  - Async transport abstraction (`SerialTransport`) in [transport/mod.rs](./crates/broker-core/src/transport/mod.rs)
- **Wave 1.1 (Parallel Workers)**:
  - `Worker Core`: [mock.rs](./crates/broker-core/src/transport/mock.rs) (`MockSerialDriver` + `MockSerialHandle` with bounded buffers, `DropOldest`/`DropNewest`, deterministic noise injection, baudrate pacing, `DisconnectAfterBytes`/`ImmediateDisconnect` faults) and [deny.toml](./deny.toml)
  - `Worker App & QA`: [main.rs](./crates/broker-cli/src/main.rs) (`up --mock`, `list-ports`, `doctor`, `export-config` via `clap`) and [.github/workflows/ci.yml](./.github/workflows/ci.yml) (Ubuntu/macOS/Windows matrix + `cargo-deny` + `cargo-audit`)

### Gate 1 Verification Summary
- `Core UI Isolation`: **PASS** (zero UI crates in `broker-core/Cargo.toml`)
- `Bounded Channels & Platform Isolation`: **PASS** (zero `unbounded_channel` or leaked `#[cfg]`)
- `Local-Only Bind (No 0.0.0.0)`: **PASS** (7 `.rs` files scanned)
- `cargo fmt --all -- --check`: **PASS**
- `cargo clippy --workspace --all-targets -- -D warnings`: **PASS** (0 warnings)
- `cargo test --workspace`: **PASS** (**33 passed**: 17 in `broker-core`, 16 in `broker-cli`, 0 failed)
- CLI Smoke: `cargo run -p broker-cli -- up --port mock0 --baud 115200 --mock` transferred `36 bytes` over loopback (`contract v1.0.0`).
- *Note*: `cargo-deny` and `cargo-audit` are not installed locally (`SKIP` without `--strict`); enforced on Ubuntu CI via `.github/workflows/ci.yml`.

---

## Next Up — Phase 2 (Wave 2.1)
- `Worker Core`: High-speed `tokio-serial` RX/TX engine with chunked reads (`1024–4096 B`), zero-copy `bytes::Bytes` fan-out, and bounded `mpsc` TX arbitration.
- `Worker App & QA`: Wire `broker-cli` commands (`up`, `list-ports`, `doctor`, `export-config`) against the engine and mock harness.
