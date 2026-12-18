# Contributing to SerialBroker

Thank you for your interest in contributing to **SerialBroker**! This guide will help you get set up, understand the architecture, and submit high-quality pull requests.

## Code of Conduct

All contributors are expected to uphold our [Code of Conduct](CODE_OF_CONDUCT.md). Please read it before participating in any project space — issues, pull requests, discussions, or chat.

---

## Development Prerequisites

### Required

| Dependency | Version / Notes |
|---|---|
| **Rust** | `1.85+` (install via [rustup](https://rustup.rs)) |
| **rustfmt** | `rustup component add rustfmt` |
| **clippy** | `rustup component add clippy` |

### Linux System Libraries

Building `broker-gui` on Linux requires the following system packages:

```bash
# Debian / Ubuntu
sudo apt install libudev-dev pkg-config libx11-dev libxcursor-dev \
  libxrandr-dev libxinerama-dev libxi-dev libgl1-mesa-dev libwayland-dev
```

These provide `udev` bindings and the X11/Wayland development headers needed by `egui`/`eframe`.

### Optional (Recommended)

| Tool | Purpose |
|---|---|
| `cargo-deny` | License & advisory auditing (`cargo install cargo-deny`) |
| `cargo-audit` | Security vulnerability scanning (`cargo install cargo-audit`) |

---

## Repository & Crate Architecture

```
SerialBroker/
├── crates/
│   ├── broker-core/    # Core engine: transport, framing, session lifecycle, protocol
│   ├── broker-cli/     # CLI frontend (up, list-ports, doctor, export-config)
│   ├── broker-tui/     # TUI frontend (ratatui-based terminal dashboard)
│   └── broker-gui/     # GUI frontend (egui/eframe desktop application)
├── packaging/          # Platform-specific packaging (deb, AppImage, msi, etc.)
├── docs/               # User manual, ADRs, troubleshooting runbooks
└── .agents/            # Agent workflow scripts and skill definitions
```

- **`broker-core`** is the single source of truth for all business logic. It exposes `BrokerCommand` (inbound) and `BrokerEvent` (outbound) as its only public interface.
- **Frontend crates** (`broker-cli`, `broker-tui`, `broker-gui`) are thin layers that translate user intent into `BrokerCommand` values and render `BrokerEvent` streams. They contain **zero** serial-port or protocol logic.

---

## Architectural Hard Rules & v1.0 Non-Goals

These rules are **non-negotiable**. Pull requests that violate them will be rejected immediately.

### Hard Rules

1. **Strict Core Isolation** — `broker-core` must have **zero** UI dependencies (`ratatui`, `egui`, `eframe`, `clap`, `crossterm`). Frontends communicate exclusively through `BrokerCommand` and `BrokerEvent`.

2. **Zero Unbounded Resources** — Never use `mpsc::unbounded_channel` or unbounded `Vec`s in hot paths. Every buffer must have a fixed capacity and an explicit drop policy (`DropOldest` / `DropNewest`).

3. **Ephemeral-by-Default (`SessionGuard`)** — Never install a background daemon or alter global OS configuration without explicit user action. All locks, sockets, symlinks, and `termios` state must be managed through the RAII `SessionGuard` pattern.

4. **Platform Isolation** — All `#[cfg(unix)]`, `#[cfg(windows)]`, and `#[cfg(target_os = "...")]` attributes must live strictly inside `platform/` and `transport/` modules. Never scatter platform-specific code across business logic.

5. **Local-Only Security** — TCP sockets must bind strictly to `127.0.0.1`. Unix sockets must use `0700` permissions. Binding to `0.0.0.0` is forbidden.

### Explicit v1.0 Non-Goals (Reject on Sight)

| Rejected Scope | Rationale |
|---|---|
| Custom Windows kernel drivers | WHQL signing cost is prohibitive; use TCP Loopback / Named Pipe + `com0com` docs |
| Cloud or remote networking (`0.0.0.0`) | Local-first tool; no SaaS dashboard or internet-facing ports |
| Full protocol analyzer IDE (Wireshark-level) | Only raw/hex/ASCII view, basic filtering, and `raw`/`line`/`COBS`/`length-prefix` framing |

---

## Testing Without Hardware

You **never** need physical serial hardware to contribute. All core features must be testable via the mock transport layer.

### Using `MockSerialDriver`

The `MockSerialDriver` (located in `crates/broker-core/src/transport/mock.rs`) implements the `SerialTransport` trait and supports:

- Configurable baud rate simulation
- Injected noise and simulated disconnects
- Programmable RX data injection for deterministic test scenarios

### Running Tests

```bash
# Run the full workspace test suite
cargo test --workspace

# Run tests for a specific crate
cargo test -p broker-core

# Run a single test by name
cargo test -p broker-core -- test_framing_cobs_roundtrip
```

Every new feature or bug fix **must** include at least one test that runs on `MockSerialDriver`. PRs without tests will not be merged.

---

## Pre-PR Verification Gate

> **No CI/CD:** this project does not run automated CI/CD. Open a pull request (merge request) and the maintainer will review and verify it manually, so please make sure the checks below pass on your machine.

Before opening a pull request, you **must** pass the full verification gate locally:

### 1. Gate Check Script

```bash
./.agents/skills/serialbroker-team/scripts/gate_check.sh
```

This script runs, in order:

1. `cargo fmt --all -- --check` — formatting
2. `cargo clippy --workspace --all-targets -- -D warnings` — lints (zero warnings allowed)
3. `cargo test --workspace` — all tests
4. Static guardrail checks (forbidden patterns, unbounded resource detection)

### 2. Dependency Auditing

```bash
cargo deny check    # License compliance and advisory bans
cargo audit        # Known vulnerability scan
```

Both commands must pass with zero errors. If `cargo deny` flags a new dependency, verify its license is compatible before proceeding.

---

## Pull Request & Commit Conventions

### Commit Message Format

Use conventional commit prefixes:

| Prefix | When to Use |
|---|---|
| `feat(...)` | New feature or capability |
| `fix(...)` | Bug fix |
| `docs(...)` | Documentation only |
| `chore(...)` | Build, CI, tooling, or dependency updates |

**Examples:**

```
feat(broker-core): add COBS framing decoder
fix(broker-cli): handle missing dialout group in doctor command
docs(readme): update Linux prerequisites
chore(ci): bump cargo-deny to 0.15
```

### Protocol Contract Stability

The `protocol.rs` file (containing `BrokerCommand`, `BrokerEvent`, and the `SerialTransport` trait) is **frozen** for v1.0. You must **never** alter these contract structs or traits without explicit Architect review and approval. If you believe a contract change is necessary, open an issue first and discuss before writing code.

### Pull Request Checklist

Before submitting, confirm:

- [ ] `gate_check.sh` passes locally
- [ ] `cargo deny check` and `cargo audit` pass
- [ ] New code includes tests using `MockSerialDriver`
- [ ] No `.unwrap()` or `.expect()` in non-test library code (use typed `BrokerError` instead)
- [ ] No unbounded channels or buffers introduced
- [ ] No platform-specific `#[cfg(...)]` outside `platform/` or `transport/`
- [ ] `protocol.rs` contract structs are unchanged (or Architect-approved)
- [ ] Commit messages follow the convention above

---

## Security Vulnerability Reporting

**Do not** open a public GitHub issue for security vulnerabilities.

Instead, follow the process described in [SECURITY.md](SECURITY.md) to report vulnerabilities privately to the maintainers. We take all reports seriously and will respond promptly.

---

Thank you for helping make SerialBroker better. If anything in this guide is unclear, open a discussion or ask in your pull request — we're happy to help.
