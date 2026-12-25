# SerialBroker — User Manual
Contract Version: `1.0.0`

---

## Table of Contents

1. [CLI Reference (`serialbroker`)](#1-cli-reference-serialbroker)
2. [TUI Dashboard (`serialbroker-tui`)](#2-tui-dashboard-serialbroker-tui)
3. [Desktop GUI (`serialbroker-gui`)](#3-desktop-gui-serialbroker-gui)
4. [Wire Framing Modes](#4-wire-framing-modes)
5. [Local IPC Virtual Ports](#5-local-ipc-virtual-ports)
6. [Ephemeral Lifecycle & Structured Logging](#6-ephemeral-lifecycle--structured-logging)

---

## 1. CLI Reference (`serialbroker`)

The `serialbroker` binary (crate `broker-cli`) is the operator-facing command-line interface for SerialBroker. It communicates exclusively through the frozen v1.0 `broker-core` contract.

### 1.1 `up` — Start the Broker

Bring the broker up against a physical or mock serial port.

```
serialbroker up --port <PORT> --baud <BAUD> [--mock]
```

| Flag | Default | Description |
|---|---|---|
| `--port <PORT>` | `/dev/ttyUSB0` | Device path of the serial port. |
| `--baud <BAUD>` | `115200` | Baud rate in bits per second. Must be greater than 0. |
| `--mock` | *(off)* | Run a zero-hardware `MockSerialDriver` loopback smoke session. No physical device required. |

**Examples**

```bash
# Start against a real device
serialbroker up --port /dev/ttyACM0 --baud 9600

# Zero-hardware loopback smoke test
serialbroker up --mock
```

When `--mock` is active the CLI:

1. Acquires a unique `SessionGuard` lock.
2. Creates a `MockSerialDriver` loopback pair.
3. Spawns a `BrokerEngine`, sends `SERIALBROKER_PING\n`, and waits for the echoed `RxData` event.
4. Reports the total bytes transferred and shuts down cleanly.

For real hardware, the CLI opens a `TokioSerialTransport`, spawns the engine, and blocks until `Ctrl+C`. The engine is then shut down gracefully.

---

### 1.2 `list-ports` — Discover Serial Ports

Enumerate available serial ports on the host system.

```
serialbroker list-ports
```

Port discovery is platform-aware:

| Platform | Discovery Path | Notes |
|---|---|---|
| **Linux** | `/dev/serial/by-id/*` | Stable symlinks keyed by USB vendor/product/serial. |
| **macOS** | `/dev/cu.*` | Call-out device nodes (no DCD wait). |
| **Windows** | `COMx` | Enumerated via the OS serial port registry. |

Each discovered port is printed with:

- **Stable ID** (if available) — a persistent identifier that survives re-plug.
- **Port name** — the OS device path (e.g., `/dev/ttyUSB0`, `COM3`).
- **Description** — human-readable device description.
- **Adapter hint** — USB adapter chipset or vendor hint, when detectable.

```
serialbroker list-ports: contract v1.0.0
  /dev/serial/by-id/usb-FTDI_FT232R_BG0I9KKT-if00-port0
  /dev/ttyUSB0 - FT232R USB UART
    adapter: FTDI FT232R
```

---

### 1.3 `doctor` — Diagnostics

Run the Phase 1 diagnostic checklist and optionally export a diagnostic bundle.

```
serialbroker doctor [--export-bundle <PATH>]
```

| Flag | Description |
|---|---|
| `--export-bundle <PATH>` | Write a JSON diagnostic bundle to the specified file path. |

The diagnostic report includes:

- **Contract version** and **platform** (OS / architecture).
- **Checklist items** — each tagged with a severity level:
  - `[ok]` — check passed.
  - `[info]` — informational note.
  - `[warn]` — non-fatal warning with optional remediation advice.
  - `[err]` — error condition with optional remediation advice.
- **Discovered port count**.

```
serialbroker doctor: contract v1.0.0
  platform: linux / x86_64
  [ok] serial_driver: tokio-serial loaded
  [info] usb_devices: 2 detected
  [warn] permissions: user not in dialout group
    remediation: sudo usermod -aG dialout $USER
  discovered ports: 2
```

When `--export-bundle` is specified, a JSON file is written containing the full diagnostic report, including the contract version, all check results, and discovered port metadata.

---

### 1.4 `export-config` — Export Port Configuration

Emit a validated `PortConfig` as pretty-printed JSON.

```
serialbroker export-config [--port <PORT>] [--baud <BAUD>] [--framing raw|line|cobs|length-prefix]
```

| Flag | Default | Description |
|---|---|---|
| `--port <PORT>` | `/dev/ttyUSB0` | Device path of the serial port. |
| `--baud <BAUD>` | `115200` | Baud rate in bits per second. |
| `--framing <FRAMING>` | `raw` | Wire framing mode. One of: `raw`, `line`, `cobs`, `length-prefix`. |

**Example**

```bash
serialbroker export-config --port /dev/ttyUSB1 --baud 19200 --framing length-prefix
```

Output:

```json
{
  "port_name": "/dev/ttyUSB1",
  "baud_rate": 19200,
  "data_bits": "Eight",
  "parity": "None",
  "stop_bits": "One",
  "flow_control": "None",
  "framing": {
    "LengthPrefix": {
      "header_bytes": 2
    }
  },
  "buffers": {
    "rx_broadcast_capacity": 1024,
    "tx_queue_capacity": 256,
    "max_chunk_bytes": 4096,
    "drop_policy": "DropOldest"
  }
}
```

The exported JSON is round-trippable: it can be deserialized back into a `PortConfig` without loss.

> **Note:** The `--framing` keyword is case-insensitive. `length-prefix`, `length_prefix`, and `lengthprefix` are all accepted.

---

## 2. TUI Dashboard (`serialbroker-tui`)

The terminal user interface provides a real-time, four-panel monitoring dashboard.

```
serialbroker-tui --port <PORT> --baud <BAUD> [--mock]
```

| Flag | Default | Description |
|---|---|---|
| `--port <PORT>` | `/dev/ttyUSB0` | Device path of the serial port. |
| `--baud <BAUD>` | `115200` | Baud rate in bits per second. |
| `--mock` | *(off)* | Use a mock serial driver for zero-hardware demonstration. |

### Dashboard Panels

The TUI is divided into four panels:

| Panel | Content |
|---|---|
| **Port Status** | Current `ConnectionState` (`Disconnected`, `Connecting`, `Connected`, `Reconnecting { attempt }`), port name, baud rate, and framing mode. |
| **Active Readers & Backpressure** | Number of active reader subscriptions, dropped RX events, dropped TX requests, and the active `DropPolicy` (`DropOldest` / `DropNewest`). |
| **Throughput** | Cumulative RX/TX byte counters, reconnect count, and derived throughput rates. |
| **Live Log** | Bounded, ring-buffered log of recent `BrokerEvent` entries (RX data, TX acks, state changes, errors). The buffer is bounded to prevent unbounded memory growth. |

### Exiting

The TUI supports three clean exit mechanisms:

| Key | Action |
|---|---|
| `q` | Quit the dashboard. |
| `Esc` | Quit the dashboard. |
| `Ctrl+C` | Quit the dashboard. |

All three keys trigger a graceful shutdown: the engine is stopped, the session lock is released, and the terminal is restored.

---

## 3. Desktop GUI (`serialbroker-gui`)

The desktop graphical interface provides a full-featured control panel for SerialBroker.

```
serialbroker-gui [--mock] [--fps 30..60]
```

| Flag | Default | Description |
|---|---|---|
| `--mock` | *(off)* | Launch with a mock serial driver (no hardware required). |
| `--fps <N>` | `30` | Target refresh rate for the log viewer. Accepted range: `30`–`60`. |

### GUI Sections

#### Port Scanner

- Discovers and lists all available serial ports on the host system (same platform-aware enumeration as `serialbroker list-ports`).
- Displays stable IDs, port names, descriptions, and USB adapter hints.
- Refresh button to re-scan.

#### Baud / Framing Controls

- **Baud rate** selector — choose from common rates or enter a custom value.
- **Framing mode** selector — `Raw`, `Line`, `COBS`, or `LengthPrefix` (1, 2, or 4-byte header).
- Connect / Disconnect buttons to manage the broker lifecycle.

#### Runtime Virtual Ports

- Add and remove virtual port endpoints at runtime.
- Supports TCP loopback (`127.0.0.1`) and Unix domain socket virtual ports.
- Each virtual port can be configured as **read-only** or **read-write**.
- Virtual port events (`VirtualPortAdded`, `VirtualPortRemoved`) are reflected in the UI.

#### Raw / Hex / ASCII Log Viewer + Filter

- Displays incoming and outgoing data in three view modes:
  - **Raw** — raw byte stream as text.
  - **Hex** — hexadecimal dump with offsets.
  - **ASCII** — ASCII representation with non-printable characters escaped.
- **Filter** — text-based filter to narrow log entries by content.
- Bounded ring buffer to prevent memory exhaustion during high-throughput sessions.

#### Export Diagnostics Button

- One-click export of a diagnostic bundle (JSON) containing the current session state, statistics, and configuration.
- Equivalent to `serialbroker doctor --export-bundle <PATH>`.

---

## 4. Wire Framing Modes

SerialBroker supports four wire framing modes, defined in the frozen v1.0 contract. These explicitly exclude full protocol analyzer features.

### 4.1 `Raw`

No framing. Bytes are passed through as-is with no delimiting or encoding.

```
FramingMode::Raw
```

- **Use case:** Binary protocols, raw byte streams, or when framing is handled at a higher layer.
- **Delimiter:** None.
- **Encoding:** None.

### 4.2 `Line`

Newline-delimited framing. Each message is terminated by a configurable delimiter byte (default: `\n`).

```
FramingMode::Line { delimiter: b'\n' }
```

- **Use case:** AT commands, NMEA sentences, line-oriented text protocols.
- **Delimiter:** Configurable single byte (default `0x0A` / `\n`).
- **Encoding:** None.

### 4.3 `COBS`

Consistent Overhead Byte Stuffing (COBS) encoding. Frames are delimited by zero bytes, and the payload is encoded to eliminate embedded zeros.

```
FramingMode::Cobs
```

- **Use case:** Embedded systems, reliable byte-oriented transport over links that may corrupt or lose bytes.
- **Delimiter:** `0x00` (zero byte) — used as the frame boundary.
- **Encoding:** COBS encoding applied to the payload.

### 4.4 `LengthPrefix`

Each frame is preceded by a fixed-width length header in **big-endian** byte order.

```
FramingMode::LengthPrefix { header_bytes: N }
```

| `header_bytes` | Header Width | Max Frame Size |
|---|---|---|
| `1` | 1 byte (u8) | 255 bytes |
| `2` | 2 bytes (u16) | 65,535 bytes |
| `4` | 4 bytes (u32) | 4,294,967,295 bytes |

- **Use case:** Protocols that prefix frames with a length field (e.g., SLIP-like, custom binary protocols).
- **Byte order:** Big-endian (network byte order).
- **Validation:** Only `1`, `2`, or `4` are accepted. Any other value is rejected with `ErrorCode::InvalidConfig`.

---

## 5. Local IPC Virtual Ports

SerialBroker exposes runtime virtual port endpoints for local inter-process communication. Virtual ports are **local-only** — they never bind to `0.0.0.0` or remote hosts.

### 5.1 TCP Loopback

Virtual ports can be exposed as TCP listeners on `127.0.0.1` (loopback only).

```
VirtualPortKind::TcpLoopback { port: <u16> }
```

- Binds exclusively to `127.0.0.1`.
- Suitable for local tools, scripts, and test harnesses that connect via TCP sockets.

### 5.2 Unix Domain Sockets

Virtual ports can be exposed as Unix domain sockets with restrictive permissions.

```
VirtualPortKind::UnixSocket { path: "<path>" }
```

- Socket files are created with `0700` permissions (owner read/write/execute only).
- Suitable for same-user IPC on Linux and macOS.

### 5.3 Authentication Handshake

Virtual port connections require an authentication handshake before data exchange begins.

**Handshake Protocol:**

1. The connecting client sends: `AUTH <token>\n`
2. The broker responds with one of:

| Response | Meaning |
|---|---|
| `OK` | Authentication successful. Data exchange may proceed. |
| `ERR UNAUTHORIZED` | Invalid or missing token. Connection is rejected. |

### 5.4 Read-Only Mode

Virtual ports can be registered in **read-only** mode, meaning the client can receive data but cannot send data to the serial port.

```rust
VirtualPortSpec {
    id: "my-observer".to_string(),
    kind: VirtualPortKind::TcpLoopback { port: 9100 },
    read_only: true,
}
```

If a read-only client attempts to write:

| Response | Meaning |
|---|---|
| `ERR READ_ONLY` | The virtual port is configured as read-only. Write operations are rejected. |

### 5.5 Virtual Port Lifecycle

Virtual ports are managed at runtime through `BrokerCommand` messages:

- **Add:** `BrokerCommand::AddVirtualPort(VirtualPortSpec)` — registers a new virtual endpoint. The broker emits `BrokerEvent::VirtualPortAdded { id }`.
- **Remove:** `BrokerCommand::RemoveVirtualPort { id }` — deregisters an existing virtual endpoint. The broker emits `BrokerEvent::VirtualPortRemoved { id }`.

---

## 6. Ephemeral Lifecycle & Structured Logging

### 6.1 Ephemeral Lifecycle (`SessionGuard` & `session.lock`)

SerialBroker uses a `SessionGuard` to enforce single-instance semantics and clean up stale sessions.

**How it works:**

1. When the broker starts, `SessionGuard::acquire()` creates a `session.lock` file associated with the target port.
2. If a previous session crashed or was killed without cleanup, the lock file may be stale. `SessionGuard` detects and recovers stale locks automatically, emitting a warning:

   ```
   warning: recovered stale session lock for port /dev/ttyUSB0
   ```

3. When the broker shuts down cleanly (via `Ctrl+C`, `q`, or programmatic shutdown), the `SessionGuard` is dropped, which removes the lock file.

**Key properties:**

- Lock files are scoped per port to allow multiple brokers on different ports.
- Stale lock recovery is automatic — no manual intervention required.
- The guard uses PID-based and atomic counter-based naming to avoid collisions during parallel test execution.

### 6.2 Structured Logging

SerialBroker uses the `tracing` crate for structured logging. Log level is controlled via the `RUST_LOG` environment variable.

**Common configurations:**

| Environment Variable | Effect |
|---|---|
| `RUST_LOG=info` | Show info-level and above messages from all crates. |
| `RUST_LOG=broker_core=debug` | Show debug-level messages from `broker-core` only; other crates default to `warn`. |
| *(unset)* | Defaults to `warn` — only warnings and errors are shown. |

**Examples:**

```bash
# General operational visibility
RUST_LOG=info broker-cli up --port /dev/ttyUSB0 --baud 115200

# Deep debugging of broker-core internals
RUST_LOG=broker_core=debug broker-cli up --port /dev/ttyUSB0 --baud 115200

# Trace everything (verbose)
RUST_LOG=trace broker-cli up --mock
```

All structured log output is written to **stderr**, keeping stdout clean for machine-readable output (such as `export-config` JSON).

---

*SerialBroker — Contract v1.0.0*
