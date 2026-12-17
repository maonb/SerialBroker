# Security Policy

## Local-First Security Model

SerialBroker is intentionally designed as a **local-first, zero-footprint** tool:

- TCP virtual port endpoints bind strictly to loopback (`127.0.0.1`). Wildcard/remote binds (`0.0.0.0`) are prohibited.
- Unix domain sockets are created with owner-only `0700` permissions and cleaned up on graceful shutdown.
- Optional IPC session tokens (`AUTH <token>`) are verified using constant-time byte comparison (`constant_time_eq`) and are never logged.
- Diagnostic bundles (`broker-cli doctor --export-bundle`) automatically redact `AUTH <token>` and `token=...` values before writing to disk.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

1. Use **GitHub Security Advisories** ("Report a vulnerability" under the repository's **Security** tab) to submit details privately.
2. Include the affected crate/component, reproduction steps, OS/version, and potential impact.
3. Maintainers will acknowledge receipt within 72 hours and coordinate a fix and advisory disclosure.

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` / `main` | Yes |
