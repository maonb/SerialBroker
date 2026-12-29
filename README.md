<div align="center">

# SerialBroker

**Zero-runtime, ~2 MB single-binary Rust UART/Serial multiplexer (`65 µs` p99 fan-out)**  
Share **1 physical serial port** safely across human engineers, legacy serial tools, and AI agents — simultaneously, with zero `"Device or resource busy"` errors.

[![CI](https://github.com/maonb/SerialBroker/actions/workflows/ci.yml/badge.svg)](https://github.com/maonb/SerialBroker/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/maonb/SerialBroker)](https://github.com/maonb/SerialBroker/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#contributing--licensing)
[![Rust: 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)

<img src="docs/assets/demo.gif" alt="SerialBroker Demo — 1 physical UART shared across TUI, Read-Only AI Agent, and Legacy PTY/RFC2217 CLI" width="900" />

</div>

---

## ⚡ One-Line Install & Instant Demo

**Linux static binary** (`~2 MB` `musl`, zero runtime / zero `glibc` dependencies):
```bash
curl -fsSL https://github.com/maonb/SerialBroker/releases/download/v0.1.9/serialbroker-cli-0.1.9-x86_64-linux-musl.tar.gz | sudo tar -xz -C /usr/local/bin ./serialbroker
```

**Ubuntu / Debian `.deb`** (bundles `serialbroker`, `serialbroker-tui`, `serialbroker-gui`, and `udev` non-root USB rules):
```bash
curl -fsSLo /tmp/serialbroker.deb https://github.com/maonb/SerialBroker/releases/download/v0.1.9/serialbroker_0.1.9_amd64.deb && sudo apt-get install -y /tmp/serialbroker.deb
```

**Cargo** (Linux, macOS, Windows):
```bash
cargo install --git https://github.com/maonb/SerialBroker.git broker-cli broker-tui
```

**Try right now — no board required (`--mock` hardware simulator):**
```bash
serialbroker-tui --mock          # 4-panel terminal dashboard
serialbroker up --mock           # CLI loopback smoke test
serialbroker-gui --mock          # Desktop 2D VT100 GUI + virtual port manager
```

<details>
<summary><b>More install options (APT Repository for auto-updates, macOS Universal, Windows MSI/ZIP)</b></summary>

#### Ubuntu / Debian (Signed APT Repository — `amd64` & `arm64`)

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

sudo apt-get update && sudo apt-get install -y serialbroker
```

| Platform / Package | Notes |
|---|---|
| **Linux `.deb`** (`amd64` / `arm64`) | Installs `serialbroker`, `serialbroker-tui`, `serialbroker-gui`, manpages, `.desktop` launcher, icon, and `/usr/lib/udev/rules.d/70-serialbroker.rules` (`TAG+="uaccess"` non-root UART access) |
| **Linux static `musl`** | Single binary, zero `glibc` dependency; runs on any `x86_64` Linux distro or container |
| **macOS Universal** | `arm64` + `x86_64` universal binary (unsigned open-source build: Right-click → Open on first launch) |
| **Windows** | `.msi` installer (WiX) & portable `.zip` — see [`docs/WINDOWS_COM0COM.md`](docs/WINDOWS_COM0COM.md) for `com0com` virtual COM port pairing |

</details>

---

## 🥊 Why SerialBroker Instead of `ser2net` or `socat`?

| Capability | **SerialBroker** (Rust) | `ser2net` | `socat` | `minicom` / `picocom` |
|---|:---:|:---:|:---:|:---:|
| **1 UART → N concurrent clients** (zero-copy fan-out) | ✅ **`65 µs` p99** | ⚠️ Config-heavy | ❌ 1-to-1 pipe | ❌ Single owner (`EBUSY`) |
| **Safe `read_only` ports** (AI agents can't corrupt TX) | ✅ Per-endpoint | ❌ | ❌ | ❌ |
| **Slow-reader isolation** (1 stalled client won't freeze UART) | ✅ Bounded ring | ❌ Stalls/blocks | ❌ Blocks pipe | N/A |
| **Virtual endpoints** (TCP, Unix `0700`, PTY `/tmp/ttyV-*`, **RFC 2217**) | ✅ All 4 built-in | TCP / RFC 2217 | PTY / TCP / Unix | ❌ None |
| **Crash recovery** (`kill -9` `termios` & stale lock cleanup) | ✅ RAII + PID check | ⚠️ Daemon state | ❌ Broken TTY | ❌ Stale lockfile |
| **Interactive UI included** (CLI + TUI + 2D VT100 Desktop GUI) | ✅ All 3 | ❌ Headless only | ❌ CLI pipe only | TUI / CLI only |
| **Footprint & setup** | **Zero-config, ~2 MB single binary** | YAML + daemon | Cryptic CLI flags | Local TTY only |

---

## 💡 Built for Human + AI Pair Embedded Development

Linux/macOS/Windows serial ports (`/dev/ttyUSB*`, `/dev/ttyACM*`, `COMx`) are **single-owner**: when `minicom`, `picocom`, or an automated test opens the port, nobody else can attach.

- If **you** keep the console open, your **AI agent or test script** is locked out (`Device or resource busy`).
- If **the AI agent** opens the port, **you** fly blind — and an errant write can interrupt U-Boot or corrupt commands.
- If a tool crashes (`SIGKILL`), stale lockfiles and mangled `termios` flags break the next session.

**SerialBroker** takes sole ownership of the physical UART once and multiplexes it cleanly:
- **Open together:** Attach unlimited local readers over TCP loopback (`127.0.0.1`), Unix sockets (`0700`), virtual PTYs (`/tmp/ttyV-*` for `picocom`/`minicom`), and **RFC 2217** (with baud, DTR/RTS, and buffer purge negotiation).
- **Observe together:** Every RX chunk is fanned out via zero-copy `bytes::Bytes` at **`407 Mbps` / `65 µs` p99** with bounded backpressure so a stalled script never slows down your live terminal.
- **Operate safely:** Give AI agents and loggers a `read_only` endpoint (`ERR READ_ONLY` on write) while you keep full interactive 2D VT100 control (`vim`, `htop`, `menuconfig`, `Ctrl+F` search).

---

## ✨ Key Features

- **Three frontends, one core contract** — `serialbroker` (CLI), `serialbroker-tui` (Ratatui 4-panel dashboard), and `serialbroker-gui` (60 FPS `egui` Desktop app with full 2D VT100/ANSI alternate-screen terminal, Hex/Packet inspector, DTR/RTS controls, and saved PuTTY-style sessions).
- **Four virtual port transports** — Local TCP (`127.0.0.1`), Unix domain sockets (`0700`), Unix PTY symlinks (`/tmp/ttyV-<id>`), and **RFC 2217** (`telnet`/pySerial `rfc2217://`).
- **Wire framing modes** — `raw`, `line`, `COBS`, and big-endian `length-prefix` (`1`/`2`/`4`-byte headers).
- **Clean teardown even after `kill -9`** — RAII `SessionGuard` snapshots `termios` state and PID-scoped lockfiles, auto-reclaiming stale resources on the next run.
- **OS-aware USB UART scanner** — Resolves stable `/dev/serial/by-id/*` (Linux), `/dev/cu.*` (macOS), and `COMx` (Windows) paths with chipset detection (FTDI, CP210x, CH340, PL2303).
- **Zero-hardware test harness** — Deterministic `MockSerialDriver` simulates baud rate timing, line noise, and cable disconnects out of the box.

---

## 📊 Verified Performance & Reliability Benchmarks

| Metric | Target | Verified Result | Status |
|---|---|---|---|
| Sustained fan-out throughput (5 concurrent readers) | ≥ 3 Mbps | **407.45 Mbps** | ✅ |
| Fan-out latency p99 (5 concurrent readers) | < 2 000 µs | **65 µs** | ✅ |
| Slow-reader isolation (fast readers unaffected) | No degradation | **389.64 Mbps**, **82 µs** p99 | ✅ |
| `serialbroker` CLI release binary size | < 5 MB | **~1.98 MiB** (2 073 336 B) | ✅ |
| `SIGKILL` chaos recovery (`kill -9`, 0 orphans) | 100 % clean teardown | **4/4 passed**, 0 orphan locks | ✅ |
| Workspace test suite + real CH340 HIL probe | All pass | **178+ unit/integration + HIL passed** | ✅ |

> Measured via [`gate2_performance.rs`](crates/broker-core/tests/gate2_performance.rs) and [`gate2_chaos.rs`](crates/broker-core/tests/gate2_chaos.rs); real hardware HIL verified on WCH CH340 (`1a86:7523`).

---

## 🏗️ Architecture & Local-First Security

```text
┌──────────────┐  ┌──────────────┐  ┌──────────────┐
│  broker-cli  │  │  broker-tui  │  │  broker-gui  │
│   (clap)     │  │  (ratatui)   │  │ (eframe/egui)│
└──────┬───────┘  └──────┬───────┘  └──────┬───────┘
       │                 │                 │
       │   BrokerCommand / BrokerEvent     │
       │   (frozen protocol.rs v1.0.0)     │
       ▼                 ▼                 ▼
┌─────────────────────────────────────────────────────────┐
│                       broker-core                       │
│  ┌───────────┐  ┌───────────┐  ┌─────────────────────┐  │
│  │ engine.rs │  │framing.rs │  │ platform/           │  │
│  └─────┬─────┘  └───────────┘  │ SessionGuard (RAII) │  │
│        ▼                       └─────────────────────┘  │
│  ┌───────────────────────────────────────────────────┐  │
│  │ transport/: serial │ ipc │ pty │ rfc2217 │ mock   │  │
│  └───────────────────────────────────────────────────┘  │
└─────────────────────────────────────────────────────────┘
```

- **Strict local-only surface:** TCP virtual ports bind exclusively to `127.0.0.1` (never `0.0.0.0`); Unix sockets enforce `0700` owner-only permissions.
- **Constant-time token auth & redaction:** Optional `AUTH <token>` handshake on virtual ports; `serialbroker doctor --export-bundle diag.json` automatically redacts tokens and sensitive paths.
- **Zero unbounded queues:** Every hot-path channel is strictly bounded (`DropOldest` / `DropNewest`) with zero UI dependencies inside `broker-core`.

---

## 📚 Quick CLI Cheat Sheet & Docs

```bash
# Discover connected USB-to-UART adapters (with stable by-id paths & chipsets)
serialbroker list-ports

# Attach broker to a physical board
serialbroker up --port /dev/ttyUSB0 --baud 115200

# Launch interactive 4-panel TUI or 2D VT100 Desktop GUI
serialbroker-tui --port /dev/ttyUSB0 --baud 115200
serialbroker-gui

# Run system/permission diagnostics and export a redacted support bundle
serialbroker doctor --export-bundle diag.json
```

| Document | Description |
|---|---|
| [`docs/USER_MANUAL.md`](docs/USER_MANUAL.md) | Complete CLI, TUI, GUI, framing, and virtual port guide |
| [`docs/TROUBLESHOOTING.md`](docs/TROUBLESHOOTING.md) | Linux `dialout`/`uucp` permissions, lock recovery, diagnostic bundles |
| [`docs/ADRS.md`](docs/ADRS.md) | Architecture Decision Records & core invariants |
| [`docs/WINDOWS_COM0COM.md`](docs/WINDOWS_COM0COM.md) | Windows `com0com` virtual COM port pairing guide |
| [`docs/APT_AND_PPA_PUBLISHING.md`](docs/APT_AND_PPA_PUBLISHING.md) | GitHub Pages APT repo & Debian/Ubuntu packaging guide |

---

## 🤝 Contributing & Licensing

Contributions, issues, and feature requests are welcome! See [`CONTRIBUTING.md`](CONTRIBUTING.md), [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md), and [`SECURITY.md`](SECURITY.md).

Licensed under either **[MIT](LICENSE-MIT)** or **[Apache-2.0](LICENSE-APACHE)** at your option.
