# SerialBroker

[![CI](https://github.com/maonb/SerialBroker/actions/workflows/ci.yml/badge.svg)](https://github.com/maonb/SerialBroker/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/maonb/SerialBroker)](https://github.com/maonb/SerialBroker/releases)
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

- **Three frontends, one core** — CLI (`serialbroker`), TUI (`serialbroker-tui`), and Desktop GUI (`serialbroker-gui`) communicate with the engine exclusively through a frozen `BrokerCommand` / `BrokerEvent` protocol.
- **Fan-out architecture** — a single serial session is broadcast to unlimited concurrent readers via zero-copy `bytes::Bytes` with bounded channels and explicit backpressure.
- **Clean teardown after `SIGKILL`** — `SessionGuard` (RAII) snapshots `termios` state and PID lockfiles; stale resources are auto-cleaned on the next launch. Chaos-tested with `kill -9`.
- **Zero hardware required for development** — `MockSerialDriver` simulates baud rates, noise, and disconnects so every feature is testable without physical devices.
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
| `serialbroker` CLI release binary size | < 5 MB | **~1.98 MiB** (2 073 336 bytes) | ✅ |
| `SIGKILL` chaos recovery (0 orphans) | 100 % clean teardown | **4/4 passed**, 0 orphan resources | ✅ |
| Workspace test suite | All pass | **178 passed**, 0 failed | ✅ |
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

**Hard architecture rules (verified by maintainers during merge request review):**
- `broker-core` contains **zero** UI dependencies (`ratatui`, `egui`, `clap`).
- All `#[cfg(unix)]` / `#[cfg(windows)]` code is isolated in `platform/` and `transport/`.
- Every channel is bounded; no `mpsc::unbounded_channel` in hot paths.

---

## How SerialBroker Compares

| Feature | SerialBroker | `minicom` / `picocom` / `tio` | `socat` | `ser2net` |
|---|:---:|:---:|:---:|:---:|
| Multiple concurrent readers on 1 UART | ✅ Fan-out | ❌ Single owner | ❌ 1-to-1 | ⚠️ Limited |
| Safe `read_only` mode for AI / observers | ✅ | ❌ | ❌ | ❌ |
| Slow-reader isolation (bounded backpressure) | ✅ | N/A | ❌ | ❌ |
| Auto `termios` + lock recovery after `kill -9` | ✅ RAII | ❌ Stale lock | ❌ | ⚠️ |
| Built-in CLI + TUI + 2D VT100 Desktop GUI | ✅ | TUI/CLI only | CLI only | Daemon only |
| Local-first security (`127.0.0.1`, `0700`, token) | ✅ | Local TTY | Manual | Network daemon |

---

## Quick Start

### Installed Binaries (APT / `.deb`)

```bash
# Discover connected USB-to-UART adapters
serialbroker list-ports

# Run zero-hardware loopback smoke test
serialbroker up --port mock0 --baud 115200 --mock

# Launch TUI dashboard or Desktop GUI
serialbroker-tui --mock
serialbroker-gui --mock

# Run diagnostics and export a redacted bundle
serialbroker doctor --export-bundle diag.json
```

### From Source (Cargo)

```bash
# Start a mock serial session
cargo run -p broker-cli -- up --port mock0 --baud 115200 --mock

# Launch the TUI dashboard
cargo run -p broker-tui -- --mock

# Launch the desktop GUI
cargo run -p broker-gui -- --mock
```

---

## Installation

### Ubuntu / Debian (APT Repository — `amd64` & `arm64`)

```bash
curl -fsSL https://maonb.github.io/SerialBroker/serialbroker.gpg \
  | sudo tee /usr/share/keyrings/serialbroker.gpg >/dev/null

cat <<'EOF' | sudo tee /etc/apt/sources.list.d/serialbroker.sources >/dev/null
Types: deb
URIs: https://maonb.github.io/SerialBroker
Suites: stable
Components: main
Signed-By: /usr/share/keyrings/serialbroker.gpg
EOF

sudo apt-get update
sudo apt-get install -y serialbroker
```

### Linux (Direct `.deb` / Static Binary)

```bash
# Direct .deb install from GitHub Releases
sudo apt-get install -y ./serialbroker_*_amd64.deb
```

| Package | Notes |
|---|---|
| `.deb` (`amd64` / `arm64`) | Standard Debian/Ubuntu package (bundles `serialbroker`, `serialbroker-tui`, `serialbroker-gui`, manpages, `.desktop` launcher, icon, and `/usr/lib/udev/rules.d/70-serialbroker.rules`) |
| Static `musl` binary | No glibc dependency; runs on any `x86_64` Linux |
| `70-serialbroker.rules` | `udev` rules (numbered `< 73` so `TAG+="uaccess"` grants seamless non-root USB-to-UART access) |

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
| [`docs/APT_AND_PPA_PUBLISHING.md`](docs/APT_AND_PPA_PUBLISHING.md) | Publishing guide for GitHub Pages APT repo, Launchpad PPA, and Debian/Ubuntu Universe |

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
