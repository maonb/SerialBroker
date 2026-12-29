# Changelog

All notable changes to SerialBroker are documented in this file following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.9] - 2026-12-29

### Fixed
- **Zero-hang transport & engine hardening (`broker-core`)**:
  - Added bounded PTY write timeouts (50 ms) with shutdown-prioritized `select!` so unread/paused PTY slaves never deadlock bridge teardown or GUI disconnect.
  - Propagated `IpcServer` shutdown signals into active TCP/Unix client streams with bounded write/teardown timeouts, `try_send_command` TX backpressure, and `MAX_IPC_CLIENTS` (64) semaphore caps.
  - Hardened RFC2217 client tasks against slow-reader stalls (`try_send` RX backpressure, 2 s write timeout, bounded task teardown) to prevent `BusyGuard` lockouts.
  - Added 5 s serial write timeout, non-resetting reconnect backoff timer (`tokio::pin!`), and full command handling while disconnected in `BrokerEngine`.
  - Updated `diagnostics::check_session_lock` to scan per-port `session-*.lock` files accurately.
- **Zero-freeze UI & 60 FPS hot-path optimizations (`broker-gui`)**:
  - Moved `sudo`/`pkexec` privilege escalation, 2-second hotplug port/permission/lock scans, debounced atomic `gui.json` saves (`fsync`), and diagnostic bundle exports off the UI main thread.
  - Eliminated per-frame filesystem/socket syscalls across `sidebar`, `terminal_view`, and `dialogs` using background caches, throttled vport conflict checks, and deduplicated viewport title updates.
  - Added O(1) `Arc<[VisualRowSlice]>` and `max_row_len` caches, zero-allocation CSI/SGR parsing, visible-window scrollback layout slicing, bounded per-frame byte draining (`128 KB`), bounded paste/response queues, throttled live search re-indexing, cached/virtualized Packet Log with fast hex lookup, and concurrent 500 ms bounded virtual-port shutdown.
  - Lowered idle disconnected repaint rate to 250 ms to keep idle CPU near zero.
- **CLI & TUI runtime reliability (`broker-cli`, `broker-tui`)**:
  - Added `SIGTERM` handling, early engine exit detection, and bounded 3 s shutdown timeouts in `broker-cli`.
  - Moved blocking `crossterm` polling off Tokio workers, fixed raw-mode `Ctrl+C`, bounded event draining per tick, and switched to lock-free `stats_snapshot()` in `broker-tui`.

## [0.1.8] - 2026-12-27

### Added
- **In-terminal search (`Ctrl+F`)** in `broker-gui` with live match highlighting, next/previous match navigation, command palette integration, and status bar indicators.
- **Rich mouse text selection** in `broker-gui` terminal view supporting cursor drag selection, double-click word selection, and triple-click line selection.
- **Dockerized self-hosted GitHub Actions runner** (`.github/runner/`) for Linux `x86_64` CI, `.deb` packaging, static `musl` builds, and APT repository publishing.

### Changed
- Refactored `broker-gui` terminal and `terminal_view` modules for improved readability and maintainability.
- Updated `.github/workflows/ci.yml` and `.github/workflows/release-apt.yml` to run Linux `x64` jobs on the self-hosted runner with fork PR fallback and isolated GPG signing keyrings.

## [0.1.7] - 2026-12-25

### Added
- **RFC 2217 virtual port transport** (`broker-core::transport::rfc2217`) supporting remote baud rate, DTR/RTS control lines, and RX/TX buffer purge negotiation, integrated into the `broker-gui` virtual port editor.
- **Session Editor & Terminal UI enhancements** in `broker-gui`:
  - Custom baud rate drag-value input alongside preset baud rate dropdown.
  - Bottom Send bar mode selector (`Text`, `Escaped`, `Hex`) with line ending options.
  - Status bar DTR/RTS control line toggles and RX/TX buffer purge actions.
  - Configurable terminal line wrapping with line-count and overflow visual feedback.
- **TUI event logging** in `broker-tui` for TX data and control acknowledgments.
- **Debian/Ubuntu & APT packaging**:
  - Policy-compliant `debian/` packaging (split `serialbroker` + `serialbroker-gui` packages), `packaging/linux/build-source-deb.sh` for Launchpad PPA, and roff manpages (`serialbroker(1)`, `serialbroker-tui(1)`, `serialbroker-gui(1)`).
  - Automated `.github/workflows/ci.yml` (cross-OS test + `lintian` + `.deb` install/purge smoke test) and `.github/workflows/release-apt.yml` (GitHub Release + GPG-signed GitHub Pages APT repository for `amd64`/`arm64`).

### Changed
- Standardized installed binary names to `serialbroker`, `serialbroker-tui`, and `serialbroker-gui` across Linux, macOS, and Windows packaging to prevent `/usr/bin` namespace collisions.
- Renamed udev rules to `70-serialbroker.rules` (installed to `/usr/lib/udev/rules.d/`) so `TAG+="uaccess"` executes before `73-seat-late.rules`.

## [0.1.6] - 2026-12-23

### Added
- Full 2D VT100/ANSI terminal emulator in `broker-gui` supporting full-screen TUI tools (`vi`, `vim`, `nano`, `less`, `htop`, `menuconfig`, `clear`):
  - Primary and alternate screen buffers (`CSI ?1049h`/`l`, `?47h`/`l`, `?1047h`/`l`) preserving scrollback and cursor state.
  - 2D cursor positioning (`CUP`/`HVP`, `CUU`/`CUD`/`CUF`/`CUB`, `VPA`, `RI`), scroll regions (`DECSTBM`), line/character insert & delete (`IL`/`DL`/`ICH`/`DCH`), and `ED`/`EL` (`clear` `CSI H 2J 3J`).
  - Dynamic viewport resizing (`rows x cols`), SGR background/inverse/underline/256-color/TrueColor, DEC Special Graphics box-drawing, `DECCKM` application cursor keys, and `DSR`/`DA` cursor position responses.

## [0.1.5] - 2026-12-19

### Added
- Clipboard paste support in `broker-gui` (`arboard`) with UART-safe inter-line pacing delays (25 ms) to prevent RX FIFO overflow on multi-line pastes.
- Configurable terminal font size with safe clamping (`clamp_terminal_font_size`) and persistent settings.
- Cross-platform monospace font discovery and fallback chain loader (`JetBrains Mono NL`, `Fira Code`, `DejaVu Sans Mono`, etc.) for Linux, macOS, and Windows.

## [0.1.2] - 2026-12-18

### Added
- Painted LED status indicator on virtual port cards in `broker-gui` (`ON` / `OFF` visual state).
- Session-scoped virtual port naming, multi-instance badges, and live conflict warnings in `broker-gui`.

### Fixed
- Synced virtual port `ON`/`OFF` state with live `ipc_servers` and hardened multi-instance support across `broker-core` and `broker-gui`.
- Scoped `SessionGuard` lockfile per canonical serial port to prevent cross-port lock collisions.

## [0.1.1] - 2026-12-18

### Added
- **GUI v2 UX Overhaul (U1 + U2 core)**:
  - Persistent user configuration (`$XDG_CONFIG_HOME/serialbroker/gui.json`, atomic save, mode `0600`, `.bak` recovery on corruption; `mock_mode` is never persisted).
  - PuTTY-style saved sessions with full serial parameters (baud, data bits, parity, stop bits, flow control, framing, line ending, USB `by-id` binding, color tag, auto-connect) and visible `Connect` / `Edit` / `Del` controls.
  - Persistent virtual ports that survive disconnect (`Suspended` state) and reactivate with 1 click (or auto-activate on connect), with `Copy` endpoint and `CLI` command helpers.
  - Unix PTY virtual port backend (`broker-core::transport::pty`) supporting `/tmp/ttyV-<id>` symlinks for `picocom` / `minicom` / `cutecom`.
  - In-app `sudo` privilege escalation dialog (`broker-core::platform::privilege`) with strict allowlisted commands (`setfacl` temporary ACL, `usermod -aG dialout`), `pkexec` option, and in-memory password zeroing (never saved or logged).
  - Revamped VS Code–style Activity Rail + single collapsible sidebar, Welcome view, Command Palette (`Ctrl+Shift+P`), Focus Mode (`F11`), clickable status bar chips with EMA throughput rates, always-accessible bottom Send bar + Packet Log + Events Log, and non-blocking toast notifications.
  - Background 2-second USB hotplug port refresh with `[LOCK]` permission badge.

## [0.1.0] - 2026-12-17

### Added
- **Phase 1 — Contract & Mock Harness (Gate 1)**:
  - Workspace crates: `broker-core`, `broker-cli`, `broker-tui`, `broker-gui`.
  - Frozen v1.0 contract (`CONTRACT_VERSION = "1.0.0"`) in `broker-core::protocol` (`BrokerCommand`, `BrokerEvent`, `PortConfig`, `BufferPolicy`, `FramingMode`, `DropPolicy`, `ErrorCode`, `BrokerError`).
  - `SerialTransport` trait and deterministic `MockSerialDriver` (bounded ring/channel buffers, noise injection, baudrate simulation, fault injection).
  - Cross-OS GitHub Actions CI matrix (`ubuntu-latest`, `macos-latest`, `windows-latest`) with `cargo fmt`, `clippy`, `test`, `cargo-deny`, and `cargo-audit`.
- **Phase 2 — High-Speed Engine, Framing & Ephemeral Lifecycle (Gate 2)**:
  - `BrokerEngine` with chunked reads (`1024–4096 B`), zero-copy `bytes::Bytes` broadcast fan-out, bounded `mpsc` TX arbitration, and exponential-backoff auto-reconnect (`ReconnectPolicy`).
  - `FrameDecoder` and `encode_frame` for `Raw`, `Line`, `COBS`, and `LengthPrefix` (`1`/`2`/`4` bytes).
  - RAII `SessionGuard` with PID lockfile, `SIGKILL` stale resource auto-cleanup, and Unix `termios` snapshot/restore isolated in `platform/`.
  - `broker-tui` (`ratatui` 4-panel dashboard) and `broker-cli` (`up`, `list-ports`, `doctor`, `export-config`), with `broker-cli` release footprint `~2.0 MB` (`< 5 MB`).
- **Phase 3 — Desktop GUI, Local IPC Security & HIL/Soak Suite (Gate 3)**:
  - `IpcServer` (`127.0.0.1` strict TCP loopback, `0700` Unix domain sockets, optional constant-time `AUTH <token>`, `read_only` mode).
  - OS-aware port scanner (`scan_os_ports` for `/dev/serial/by-id/*`, `/dev/cu.*`, `COMx`, and FTDI/CP210x/CH340/PL2303 classification).
  - `tracing` structured logging and `broker-cli doctor --export-bundle` with automatic token redaction.
  - `broker-gui` (`eframe`/`egui`) with `30–60 FPS` throttled rendering, OS port scanner, virtual port add/remove, and Raw/Hex/ASCII log viewer.
- **Phase 4 — Open-Source & GitHub Community Release (Gate 4)**:
  - Dual `MIT OR Apache-2.0` licensing (`LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`), `CODE_OF_CONDUCT.md`, `SECURITY.md`, `CONTRIBUTING.md`, GitHub issue/PR templates, and `dependabot.yml`.
  - Cross-platform packaging (`packaging/linux/build-deb.sh`, `99-serialbroker.rules`, `build-appimage.sh`, `packaging/macos/build-universal.sh`, `packaging/windows/serialbroker.wxs`) and `.github/workflows/release.yml` with SLSA build provenance attestation.
  - Full documentation suite (`README.md`, `docs/USER_MANUAL.md`, `docs/TROUBLESHOOTING.md`, `docs/ADRS.md`, `docs/WINDOWS_COM0COM.md`, `docs/SOAK_AND_RELEASE_CHECKLIST.md`).
