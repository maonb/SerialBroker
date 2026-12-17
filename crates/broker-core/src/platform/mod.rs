//! OS-specific lifecycle and terminal guards (RAII `SessionGuard`, `termios`, IPC permissions).
//!
//! All `#[cfg(unix)]` and `#[cfg(windows)]` platform logic in `broker-core` is isolated
//! inside `platform/` and `transport/`.
