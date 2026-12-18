# SerialBroker

[![CI](https://github.com/maonb0/SerialBroker/actions/workflows/ci.yml/badge.svg)](https://github.com/maonb0/SerialBroker/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/maonb0/SerialBroker)](https://github.com/maonb0/SerialBroker/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#licensing)
[![Rust: 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)

---

## Why SerialBroker? (Motivation)

Embedded development is no longer a solo job: **a human engineer and an AI agent now work on the same board at the same time.** The UART console is the one channel both of them need — boot logs, kernel panics, shell prompts, firmware debug output.

But Linux serial ports (`/dev/ttyUSB*`, `/dev/ttyACM*`) are effectively **single-owner**: when `minicom`, `picocom` or a flashing script opens the port, nobody else can reliably open it. In practice this means:

- The engineer watches the console, so the AI agent **cannot observe** the same output.
- The AI agent runs a test or flashes firmware, so the engineer **loses the live view** and cannot step in.
- Two parties writing at once corrupt each other's commands, with no arbitration or visibility.
- A crashed tool leaves stale locks and a broken `termios` state that block the next session.

**SerialBroker removes this limit.** It is the sole owner of the physical port and exposes it to many clients at once, so that humans and AI can:

| Goal | How |
|---|---|
| **Open together** | Any number of clients attach to one port through a local broker, with no "device busy" errors. |
| **Observe together** | Every byte is fanned out to all readers, so the human TUI/GUI and the AI agent see the same stream in real time. |
| **Operate together** | Writes are brokered, and `read_only` mode lets an AI (or human) watch safely without touching the device. |

The result is true human–AI pair development for embedded products: the AI can run commands and analyze logs while the engineer watches, intervenes and takes over at any moment, with no port juggling.

---

## Overview & Key Features

**SerialBroker** is a cross-platform, zero-footprint, high-throughput UART/Serial multiplexer that lets multiple consumers — humans, scripts, and AI agents — read and write a single physical serial port simultaneously.

- **Three frontends, one core** — CLI (`broker-cli`), TUI (`broker-tui`), and Desktop GUI (`broker-gui`) communicate with the engine exclusively through a frozen `BrokerCommand` / `BrokerEvent` protocol.
- **Fan-out architecture** — a single serial session is broadcast to unlimited concurrent readers via zero-copy `bytes::Bytes` with bounded channels and explicit backpressure.
- **Clean teardown after `SIGKILL`** — `SessionGuard` (RAII) snapshots `termios` state and PID lockfiles; stale resources are auto-cleaned on the next launch. Chaos-tested with `kill -9`.
- **Zero hardware required for development** — `MockSerialDriver` simulates baud rates, noise, and disconnects so every feature is testable in CI without physical devices.
- **Local-first security** — binds strictly to `127.0.0.1`, Unix sockets at `0700`, optional constant-time token auth. No cloud, no remote ports.
- **Framing modes** — `raw`, `line`, `COBS`, and `length-prefix` out of the box.
- **OS-aware port scanner** — resolves `/dev/serial/by-id/*` (Linux), `/dev/cu.*` (macOS), `COMx` (Windows) with USB adapter classification (FTDI, CP210x, CH340, PL2303, PL2032).

---

## Measured Performance & Quality Benchmarks

| Metric | Plan Target | Verified Result | Status |
|---|---|---|---|
| Sustained throughput (5 concurrent readers) | ≥ 3 Mbps | **407.45 Mbps** | ✅ |
| Fan-out latency p99 (5 readers) | < 2 ms (2 000 µs) | **65 µs** | ✅ |
| Slow-reader isolation (fast readers) | No degradation | **389.64 Mbps**, 82 µs p99 | ✅ |
| `broker-cli` release binary size | < 5 MB | **~1.98 MiB** (2 073 336 bytes) | ✅ |
| `SIGKILL` chaos recovery (0 orphans) | 100 % clean teardown | **4/4 passed**, 0 orphan resources | ✅ |
| Workspace test suite | All pass | **147 passed**, 0 failed | ✅ |
| Real hardware HIL probe (CH340 `1a86:7523`) | Open / close / teardown | **1 passed** | ✅ |

> Benchmarks measured locally via `gate2_performance.rs` and `gate2_chaos.rs` with `MockSerialDriver`; HIL probe on WCH CH340 at `/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`.

---

## Architecture

```
┌──────────────┐  ┌──────────────┐  ┌──────────────┐
│  broker-cli  │  │  broker-tui  │  │  broker-gui  │
│   (clap)     │  │  (ratatui)   │  │ (eframe/egui)│
└──────┬───────┘  └──────┬───────┘  └──────┬───────┘
       │                 │                 │
       │   BrokerCommand / BrokerEvent     │
       │   (frozen protocol.rs v1.0.0)     │
       ▼                 ▼                 ▼
┌─────────────────────────────────────────────────┐
│                   broker-core                   │
│                                                 │
│  ┌──────────┐  ┌──────────┐  ┌───────────────┐  │
│  │  engine   │  │ framing  │  │   platform/   │  │
│  │  .rs      │  │   .rs    │  │ SessionGuard  │  │
│  └────┬─────┘  └──────────┘  │ unix.rs       │  │
│       │                      │ windows.rs    │  │
│       │                      └───────────────┘  │
│       ▼                                         │
│  ┌─────────────────────────────────────────┐    │
│  │            transport/                   │    │
│  │  serial.rs  │ mock.rs  │ ipc.rs        │    │
│  │             │          │ scanner.rs    │    │
│  └─────────────────────────────────────────┘    │
└─────────────────────────────────────────────────┘
```

**Hard rules enforced by CI:**
- `broker-core` contains **zero** UI dependencies (`ratatui`, `egui`, `clap`).
- All `#[cfg(unix)]` / `#[cfg(windows)]` code is isolated in `platform/` and `transport/`.
- Every channel is bounded; no `mpsc::unbounded_channel` in hot paths.

---

## Quick Start

### Zero Hardware (Mock Mode)

```bash
# Start a mock serial session
cargo run -p broker-cli -- up --port mock0 --baud 115200 --mock

# Launch the TUI dashboard
cargo run -p broker-tui -- --mock

# Launch the desktop GUI
cargo run -p broker-gui -- --mock
```

### Real Serial Port

```bash
# List available serial ports
cargo run -p broker-cli -- list-ports

# Run diagnostics and export a redacted bundle
cargo run -p broker-cli -- doctor --export-bundle diag.json

# Export current configuration
cargo run -p broker-cli -- export-config
```

---

## Installation

### Linux

| Package | Notes |
|---|---|
| `.deb` | Standard Debian/Ubuntu package (bundles `broker-cli`, `broker-tui`, `broker-gui`, `.desktop` launcher, icon, and `udev` rules) |
| Static `musl` binary | No glibc dependency; runs on any x86_64 Linux |
| `99-serialbroker.rules` | `udev` rules template — install to `/etc/udev/rules.d/` for non-root serial access |

### macOS

- **Universal Binary** (`arm64` + `x86_64`)
- Unsigned open-source build — macOS Gatekeeper will prompt on first launch. Right-click → Open or adjust Security preferences to allow.

### Windows

- **`.msi`** installer (WiX)
- **`.zip`** portable archive
- See [`docs/WINDOWS_COM0COM.md`](docs/WINDOWS_COM0COM.md) for `com0com` virtual port pairing with legacy applications.

---

## Local-First Security

SerialBroker is designed as a **local-only tool**. It never binds to `0.0.0.0` or exposes network services.

| Mechanism | Detail |
|---|---|
| TCP loopback | Strict `127.0.0.1` bind only |
| Unix sockets | Created with `0700` permissions (owner-only) |
| Session token auth | Optional constant-time `AUTH <token>` comparison |
| Diagnostic bundles | All sensitive fields (paths, tokens) are redacted via `redact_sensitive_line` before export |
| Read-only enforcement | `read_only` flag prevents write operations on shared ports |

---

## Documentation

| Document | Description |
|---|---|
| [`docs/USER_MANUAL.md`](docs/USER_MANUAL.md) | Complete user guide — commands, framing modes, GUI walkthrough |
| [`docs/TROUBLESHOOTING.md`](docs/TROUBLESHOOTING.md) | Common issues, permission fixes, diagnostic bundle interpretation |
| [`docs/ADRS.md`](docs/ADRS.md) | Architecture Decision Records — rationale behind key design choices |
| [`docs/WINDOWS_COM0COM.md`](docs/WINDOWS_COM0COM.md) | Windows `com0com` virtual port integration guide |
| [`docs/SOAK_AND_RELEASE_CHECKLIST.md`](docs/SOAK_AND_RELEASE_CHECKLIST.md) | 72-hour soak test procedure and release readiness checklist |

---

## Contributing & Licensing

We welcome contributions! Please read the guidelines before opening a PR.

| File | Purpose |
|---|---|
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | Development setup, coding standards, PR process |
| [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md) | Community expectations |
| [`SECURITY.md`](SECURITY.md) | Vulnerability reporting policy |
| [`LICENSE-MIT`](LICENSE-MIT) | MIT license text |
| [`LICENSE-APACHE`](LICENSE-APACHE) | Apache-2.0 license text |
| [`NOTICE`](NOTICE) | Third-party attribution |

This project is licensed under **either** [MIT](LICENSE-MIT) **or** [Apache-2.0](LICENSE-APACHE) at your option.
