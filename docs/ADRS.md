# Architecture Decision Records — SerialBroker

This document records the key architectural decisions made during the design and implementation of SerialBroker v1.0. Each ADR follows the Context–Decision–Consequences format and is considered **frozen** once the project reaches its corresponding Gate milestone.

---

## ADR-001: Strict Core Isolation & Frozen v1.0 Contract

| Field | Value |
|-------|-------|
| **Status** | Accepted |
| **Date** | 2025-01 |
| **Deciders** | Architect, Core Lead |
| **Gate** | Gate 1 — Contract Freeze |

### Context

SerialBroker ships three distinct frontends (CLI, TUI, GUI) that must share a single serial port simultaneously. Without a hard boundary between the core engine and presentation layers, UI dependencies (e.g., `ratatui`, `egui`, `clap`) can leak into `broker-core`, inflating the binary footprint, coupling release cycles, and making the core untestable without a display server.

The team consists of two parallel implementer streams. If the contract between core and frontends is not frozen early, concurrent development will produce merge conflicts on shared types, forcing sequential integration and blocking the frontend team.

### Decision

1. **`broker-core` is a pure library crate** with zero UI dependencies. It must not list `ratatui`, `egui`, `eframe`, `clap`, `crossterm`, or any terminal/GUI framework in its `Cargo.toml`. This is enforced by CI (`cargo deny` + manual review).

2. **All frontend↔core communication flows through two frozen enums:**
   - `BrokerCommand` — the only way a frontend instructs the core (e.g., `StartSession`, `StopSession`, `AddReader`, `RemoveReader`, `SetFraming`, `QueryStatus`).
   - `BrokerEvent` — the only way the core notifies frontends (e.g., `PortDiscovered`, `DataReceived`, `ErrorOccurred`, `SessionStarted`, `SessionStopped`, `ThroughputUpdate`).

3. **The contract is frozen at Gate 1.** After freeze, any change to `BrokerCommand` or `BrokerEvent` requires an Architect-approved PR with a new ADR. Additive changes (new variants) are permitted; breaking changes (removing/renaming variants, changing field types) are forbidden for v1.0.

4. **Frontends communicate with core via `tokio::sync::mpsc` channels** (bounded, with explicit capacity). The core exposes a `BrokerHandle` struct that wraps these channels and provides ergonomic methods (`handle.start_session(cmd)`, `handle.subscribe_events()`).

### Consequences

- **Positive:**
  - Core binary stays lean (< 5 MB target); no UI framework bloat.
  - Frontend team can develop and test against `MockSerialDriver` + mock events without waiting for core implementation.
  - Core is fully unit-testable in headless CI (no display server required).
  - Clear ownership boundary enables parallel development with disjoint file ownership.

- **Negative:**
  - Slight indirection cost: every frontend action requires serialization through a channel rather than a direct function call.
  - Contract freeze means early design mistakes in `BrokerCommand`/`BrokerEvent` shape cannot be fixed without a formal ADR amendment.

- **Neutral:**
  - The `SerialTransport` trait is also frozen at Gate 1, allowing `MockSerialDriver` to be a drop-in replacement for hardware testing.

---

## ADR-002: Zero-Copy `bytes::Bytes` Broadcast & Bounded Channels

| Field | Value |
|-------|-------|
| **Status** | Accepted |
| **Date** | 2025-01 |
| **Deciders** | Architect, Core Lead |
| **Gate** | Gate 2 — Performance & Safety Sign-off |

### Context

At 3 Mbps sustained throughput with 5 concurrent readers, the core must fan out incoming serial data to all subscribers without introducing per-reader memory copies or unbounded buffer growth. A naive `Vec<u8>` clone per subscriber would allocate ~15 MB/s of heap churn at peak, violating the zero-memory-growth KPI and causing GC-like latency spikes.

Additionally, a slow reader (e.g., a GUI rendering at 30 FPS) must not back-pressure or stall fast readers (e.g., a CLI piping to a file). Unbounded channels were explicitly banned to prevent OOM under pathological conditions.

### Decision

1. **Incoming serial data is wrapped in `bytes::Bytes`** (reference-counted, zero-copy slice). The core reads from `tokio-serial` into a single `BytesMut`, freezes it into `Bytes`, and broadcasts via `tokio::sync::broadcast::channel` with a **fixed capacity of 64 slots** (configurable at session start).

2. **Each subscriber receives the same `Bytes` clone** (which is merely an `Arc` increment — O(1), no data copy). This gives true zero-copy fan-out: 5 readers share one allocation.

3. **Slow-reader isolation via broadcast lag policy:**
   - `DropOldest` (default): if a subscriber falls behind, the oldest messages in its receive buffer are dropped. The subscriber always sees the most recent data.
   - `DropNewest` (opt-in): if the channel is full, new messages are rejected for that subscriber. Useful for lossless logging where back-pressure is acceptable.

4. **TX (write) path uses a bounded `mpsc::channel`** with capacity 32. Writers that cannot enqueue within a configurable timeout receive a `BrokerError::TxQueueFull` error rather than blocking indefinitely.

5. **No `mpsc::unbounded_channel` or unbounded `Vec` is permitted anywhere in the hot path.** This is enforced by `cargo clippy` lint configuration and code review.

### Consequences

- **Positive:**
  - Fan-out latency < 2 ms (p99) for 5 readers is achievable because the broadcast is a single `Arc` clone per subscriber.
  - Memory usage is bounded: worst case is 64 × avg_frame_size bytes in the broadcast buffer, regardless of reader count.
  - Slow readers are isolated — they cannot stall the core or other readers.
  - Zero heap allocation per fan-out event after the initial `BytesMut` freeze.

- **Negative:**
  - `DropOldest` means a slow subscriber may miss intermediate frames. This is documented and acceptable for real-time monitoring use cases.
  - Broadcast capacity (64) is a tuning parameter; too small causes drops under burst, too large increases memory. Default chosen based on benchmark at 3 Mbps with 4 KB frames.

- **Neutral:**
  - The `bytes` crate adds ~50 KB to the binary but eliminates an entire class of performance bugs.

---

## ADR-003: Ephemeral-by-Default RAII `SessionGuard` & `SIGKILL` Stale Cleanup

| Field | Value |
|-------|-------|
| **Status** | Accepted |
| **Date** | 2025-01 |
| **Deciders** | Architect, Core Lead |
| **Gate** | Gate 2 — Performance & Safety Sign-off |

### Context

SerialBroker must leave zero trace on the host system after exit — no orphan PTYs, no stale lock files, no leftover Unix sockets, no corrupted `termios` state. This is a hard reliability KPI: 100% clean teardown including after `SIGKILL` (which bypasses all Rust `Drop` implementations).

Users expect "turn it on, use it, turn it off, clean system." Installing a background daemon or modifying global OS configuration (e.g., persistent udev rules, system-wide symlinks) without explicit user consent violates the zero-footprint principle.

### Decision

1. **All ephemeral resources are managed by a single `SessionGuard` struct** using the RAII pattern:
   - PID lockfile at `~/.cache/serialbroker/session.lock` (contains PID + start timestamp).
   - Unix domain socket(s) for IPC (created in `$XDG_RUNTIME_DIR` or `/tmp` with `0700` permissions).
   - PTY/symlink pairs for virtual serial ports (platform-specific paths).
   - `termios` snapshot of the physical port (saved before modification, restored on drop).

2. **`SessionGuard::new()` performs stale cleanup on startup:**
   - Reads existing lockfile. If the PID is no longer alive (`kill -0` equivalent), the guard assumes a previous crash and removes all associated resources (lockfile, sockets, symlinks) before creating fresh ones.
   - On Unix, checks `/proc/<pid>` existence. On Windows, uses `OpenProcess` with `QUERY_LIMITED_INFORMATION`. On macOS, uses `kill(pid, 0)`.

3. **Normal exit (graceful shutdown):** `SessionGuard::drop()` removes all resources in reverse order of creation. `termios` is restored to the saved snapshot.

4. **Abnormal exit (`SIGKILL`, power loss):** `Drop` never runs. The next invocation of `SessionGuard::new()` detects the stale lockfile (dead PID) and performs the same cleanup. This is the **stale cleanup guarantee**.

5. **No background daemon.** The broker process IS the session. When it exits, the session ends. There is no systemd service, no launchd plist, no Windows service installed by default.

### Consequences

- **Positive:**
  - 100% clean teardown is achievable even after `SIGKILL` because cleanup is idempotent and triggered on next start.
  - Zero system pollution — no orphan files accumulate across crashes.
  - Users can safely `kill -9` the broker without manual cleanup.
  - `SessionGuard` is testable: inject a fake stale lockfile and verify cleanup.

- **Negative:**
  - There is a brief window (between crash and next start) where stale resources exist on disk. This is acceptable because they are inert and cleaned on next use.
  - `termios` state of a crashed session is not restored until the next broker start. If another process grabs the port in the meantime, restoration may fail (logged as warning, not error).

- **Neutral:**
  - The lockfile path is user-scoped (`~/.cache/`), avoiding root privileges for normal operation.

---

## ADR-004: Local-First IPC Security

| Field | Value |
|-------|-------|
| **Status** | Accepted |
| **Date** | 2025-01 |
| **Deciders** | Architect, Core Lead |
| **Gate** | Gate 3 — Feature Freeze & HIL Pass |

### Context

SerialBroker exposes serial port data over IPC so that multiple frontends and external tools can connect. Since this is a local-first tool with no cloud/remote networking (explicit non-goal), the IPC surface must be secured against local eavesdropping and unauthorized access without adding network-facing complexity.

Additionally, when users export diagnostic bundles (via `broker doctor --export`), sensitive data (session tokens, port configurations, partial serial data) must be redacted to prevent accidental leakage in support tickets.

### Decision

1. **TCP binding is strictly `127.0.0.1` (loopback only).** Binding to `0.0.0.0` or any non-loopback address is forbidden and will cause a startup error. This ensures no remote machine can connect to the broker's IPC endpoints.

2. **Unix domain sockets are created with `0700` permissions** (owner read/write/execute only). The socket path is placed in `$XDG_RUNTIME_DIR` (Linux) or a user-scoped temp directory, ensuring only the owning user can connect.

3. **Optional session token authentication:**
   - On session start, a random 256-bit token is generated and printed to the controlling frontend.
   - Connecting clients must present the token in their first message. Mismatched tokens result in immediate disconnection.
   - Token comparison uses **constant-time equality** (`subtle::ConstantTimeEq`) to prevent timing side-channel attacks.
   - Token auth is opt-in per session (default: enabled for GUI, configurable for CLI).

4. **Diagnostic bundle redaction:**
   - `broker doctor --export` produces a tarball containing logs, config, and system info.
   - All session tokens, IPC socket paths, and partial serial payloads are replaced with `[REDACTED]` before packaging.
   - The redaction list is maintained in a single `redact.rs` module and covered by unit tests.

5. **No TLS/mTLS for local IPC.** The loopback constraint + filesystem permissions provide sufficient isolation for a local-first tool. Adding TLS would increase binary size and complexity without meaningful security benefit for `127.0.0.1` connections.

### Consequences

- **Positive:**
  - Attack surface is minimal: no network exposure, no certificate management, no port scanning risk.
  - Constant-time token comparison prevents a class of local timing attacks.
  - Redaction ensures support workflows don't accidentally leak secrets.
  - Simple mental model: "if you can't reach loopback, you can't reach the broker."

- **Negative:**
  - Other users on the same machine cannot connect (by design — this is a feature, not a bug, for v1.0).
  - No encryption in transit means a compromised local process with `ptrace` access could sniff loopback traffic. This is out of scope for v1.0 threat model.

- **Neutral:**
  - Windows Named Pipes inherit OS-level ACLs, providing equivalent isolation without explicit permission management.

---

## ADR-005: No Custom Windows Kernel Driver in v1.0

| Field | Value |
|-------|-------|
| **Status** | Accepted |
| **Date** | 2025-01 |
| **Deciders** | Architect, Core Lead |
| **Gate** | Gate 1 — Contract Freeze |

### Context

On Linux and macOS, SerialBroker creates virtual serial ports via PTY pairs and symlinks — standard OS primitives requiring no kernel involvement. On Windows, there is no equivalent userspace PTY mechanism. Creating a virtual COM port natively would require a kernel-mode driver, which entails:

- WHQL/Attestation signing ($$$, weeks of lead time).
- Ongoing maintenance across Windows versions (10, 11, Server).
- Kernel panic risk and Blue Screen of Death (BSOD) liability.
- Secure Boot compatibility testing.

This cost is disproportionate for a v1.0 local-first tool whose primary Windows use case is serial port sharing for development and testing.

### Decision

1. **No custom Windows kernel driver will be developed or shipped in v1.0.** This is an explicit non-goal.

2. **Primary Windows virtual port mechanism: `TcpLoopback` transport.**
   - SerialBroker creates a TCP listener on `127.0.0.1:<random_port>`.
   - External tools connect via TCP and communicate as if they were on a serial port.
   - A lightweight TCP-to-COM bridge (documented, not shipped as part of the core binary) can map a TCP endpoint to a virtual COM port using third-party tools.

3. **Fallback for legacy applications requiring real COM ports: `com0com` / `hub4com`.**
   - Documentation provides step-by-step instructions for installing `com0com` (open-source, freely distributable virtual COM port driver).
   - `hub4com` is documented as an alternative for multi-port splitting scenarios.
   - SerialBroker's `SerialTransport` trait abstracts over these, so the core engine works identically regardless of the underlying transport.

4. **The `SerialTransport` trait is platform-agnostic.** Windows-specific implementations (`TcpLoopbackTransport`, `Com0ComTransport`) live in `transport/windows.rs` behind `#[cfg(windows)]`, satisfying the Platform Isolation rule.

5. **Future consideration (post-v1.0):** A custom driver may be revisited if user demand justifies the WHQL signing cost, or if Microsoft's user-mode driver framework (UMDF) gains sufficient serial port capabilities.

### Consequences

- **Positive:**
  - Eliminates weeks of driver development, signing, and testing from the v1.0 critical path.
  - No BSOD risk, no Secure Boot compatibility issues, no kernel panic liability.
  - `TcpLoopback` is cross-platform (works on all OSes), simplifying the test matrix.
  - Users with legacy COM-only apps have a documented, community-supported workaround.

- **Negative:**
  - Windows users cannot get a "plug and play" virtual COM port out of the box without installing `com0com`.
  - TCP-based virtual ports require external tools to bridge to COM ports, adding a step to the Windows workflow.
  - Slight feature asymmetry between Unix (native PTY) and Windows (TCP + optional com0com) in v1.0.

- **Neutral:**
  - The `SerialTransport` trait ensures that if a native Windows PTY solution emerges, it can be added as a new transport implementation without changing core logic.
  - The decision is reversible: a future version can add a driver without breaking the existing API contract.

---

## ADR-006: User Config Persistence vs. Ephemeral-by-Default

- **Status:** Accepted
- **Context:** Users need PuTTY-style saved serial sessions, persistent virtual port definitions (so disconnecting does not erase them), and UI layout preferences across restarts.
- **Decision:** Persist user-authored configuration as atomic JSON (`$XDG_CONFIG_HOME/serialbroker/gui.json`, mode `0600` on Unix) with forward schema migrations and `.bak` recovery on corruption. Sudo passwords are **never** persisted, and virtual port session tokens are omitted unless the user explicitly opts in (`remember_token`).
- **Consequences:** This does **not** violate *Ephemeral-by-Default*: all runtime OS resources (sockets, PTYs, symlinks, lockfiles, termios snapshots) remain strictly ephemeral and managed by `SessionGuard`.
