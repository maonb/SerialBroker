# Changelog

All notable changes to SerialBroker are documented in this file following
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
