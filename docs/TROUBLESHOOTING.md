# Troubleshooting Guide

This guide covers common issues encountered when running SerialBroker and their solutions.

---

## Table of Contents

1. [Linux: Permission Denied on Serial Ports](#linux-permission-denied-on-serial-ports)
2. [Busy Port / Stale `session.lock`](#busy-port--stale-sessionlock)
3. [macOS: `/dev/cu.*` vs `/dev/tty.*` and Gatekeeper](#macos-devcu-vs-devtty-and-gatekeeper)
4. [Windows: COM Ports, SmartScreen, and `com0com`](#windows-com-ports-smartscreen-and-com0com)
5. [USB Hot-Unplug and Backpressure Lag](#usb-hot-unplug-and-backpressure-lag)
6. [Submitting Bug Reports](#submitting-bug-reports)

---

## Linux: Permission Denied on Serial Ports

On most Linux distributions, serial port devices (e.g., `/dev/ttyUSB0`, `/dev/ttyACM0`) are owned by `root` and restricted to the `dialout` (or sometimes `uucp`) group. If you see a "Permission denied" error when SerialBroker tries to open a port, follow these steps.

### 1. Install the udev rules

SerialBroker ships a udev rules file that grants group-level access to common USB-to-UART chipsets (FTDI, Silicon Labs CP210x, WCH CH340, Prolific PL2303, and generic CDC-ACM devices):

```bash
sudo cp packaging/linux/99-serialbroker.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
sudo udevadm trigger
```

After running these commands, unplug and replug your serial adapter (or reboot) so the new rules take effect.

### 2. Add your user to the serial group

The udev rules assign group ownership to `dialout`. Add your user to that group:

```bash
sudo usermod -aG dialout $USER
```

> **Note:** On some distributions (e.g., Arch Linux), the group may be named `uucp` instead of `dialout`. Check with `ls -l /dev/ttyUSB0` to see which group owns the device.

### 3. Re-login or use `newgrp`

Group membership changes do not take effect in existing shell sessions. Either:

- **Log out and log back in**, or
- Run `newgrp dialout` in your current shell to apply the change immediately.

### 4. Verify with `broker-cli doctor`

Run the built-in diagnostic to confirm permissions are correct:

```bash
broker-cli doctor
```

Look for the `serial_permissions` check in the output. A severity of `Ok` means your user can access serial ports. If it reports `Warn`, follow the remediation hint printed alongside the check.

---

## Busy Port / Stale `session.lock`

SerialBroker uses a `SessionGuard` mechanism to prevent two broker instances from opening the same serial port simultaneously. When a session starts, a lock file is written to:

```
~/.cache/serialbroker/session.lock
```

### How `SessionGuard` works

The lock file contains JSON metadata including the **PID** of the owning process and the **port name**. When a new session attempts to acquire the lock, `SessionGuard` reads the existing lock file and checks whether the recorded PID is still alive:

- **Live PID** — The process is still running. The lock is considered valid and the new session is rejected with a "port busy" error.
- **Dead PID** — The process no longer exists (e.g., it was killed with `SIGKILL` and could not clean up). The lock is considered **stale** and can be safely removed.

### When to inspect the lock file

If you encounter a "port busy" or "session already active" error but you are certain no other SerialBroker instance is running, the lock file is likely stale. This can happen after:

- A hard kill (`kill -9` / `SIGKILL`) of the broker process
- A system crash or power loss
- An unclean shutdown (e.g., container teardown without graceful exit)

### Safe recovery steps

1. **Check if the PID is still alive:**

   ```bash
   cat ~/.cache/serialbroker/session.lock
   ```

   Look at the `pid` field in the JSON output, then verify:

   ```bash
   kill -0 <pid> 2>/dev/null && echo "alive" || echo "dead"
   ```

2. **If the process is dead, remove the stale lock:**

   ```bash
   rm ~/.cache/serialbroker/session.lock
   ```

3. **Alternatively, use `broker-cli doctor`** — it automatically detects stale locks and reports them with a `Warn` severity and a remediation suggestion.

> **Warning:** Do not remove the lock file if the PID is still alive. Doing so may result in two processes competing for the same serial port, causing data corruption.

---

## macOS: `/dev/cu.*` vs `/dev/tty.*` and Gatekeeper

### Why SerialBroker uses `/dev/cu.*` (callout devices)

macOS exposes each serial port as two device nodes:

| Device pattern | Type | Behavior |
|---|---|---|
| `/dev/tty.*` | Terminal (dial-in) | Blocks until a carrier detect (CD) signal is asserted. Intended for incoming connections. |
| `/dev/cu.*` | Callout | Opens immediately without waiting for CD. Intended for outgoing connections. |

SerialBroker intentionally uses `/dev/cu.*` callout devices because they open without blocking on hardware flow-control signals. This is the correct choice for host-to-device communication where the host initiates the connection.

If you see a port listed as `/dev/tty.usbserial-XXXX` in your system but SerialBroker does not show it, look for the corresponding `/dev/cu.usbserial-XXXX` entry instead.

### Unsigned builds and Gatekeeper

SerialBroker is an open-source project distributed without an Apple Developer ID code-signing certificate. macOS Gatekeeper may block execution with a warning such as:

> *"SerialBroker" cannot be opened because the developer cannot be verified.*

To run an unsigned build, use one of these methods:

**Option A — Remove the quarantine attribute:**

```bash
xattr -dr com.apple.quarantine /path/to/SerialBroker.app
```

Or for a CLI binary:

```bash
xattr -d com.apple.quarantine /path/to/broker-cli
```

**Option B — Allow via System Settings:**

1. Attempt to open the application — macOS will block it.
2. Open **System Settings → Privacy & Security**.
3. Scroll down to the section that says *"SerialBroker was blocked from use because it is not from an identified developer."*
4. Click **Open Anyway** and confirm.

> **Security note:** Only bypass Gatekeeper for builds you have compiled yourself or obtained from a trusted source.

---

## Windows: COM Ports, SmartScreen, and `com0com`

### SmartScreen notice for unsigned builds

SerialBroker Windows binaries are not code-signed with an EV certificate. When you run a downloaded binary for the first time, Windows SmartScreen may display:

> *"Windows protected your PC — Microsoft Defender SmartScreen prevented an unrecognized app from starting."*

To proceed:

1. Click **More info** on the SmartScreen dialog.
2. Click **Run anyway**.

This is expected behavior for open-source software distributed without a paid code-signing certificate.

### COM port naming

Windows enumerates serial ports as `COM1`, `COM2`, etc. (or `COM10`, `COM11`, etc. for higher numbers). SerialBroker accepts these directly as port identifiers. You can list available ports with:

```
broker-cli doctor
```

The `port_scan` check will enumerate all detected serial ports on the system.

### Virtual COM pairs with `com0com`

If you need to test SerialBroker or bridge legacy applications that require virtual COM port pairs, see the dedicated guide:

📄 **[docs/WINDOWS_COM0COM.md](WINDOWS_COM0COM.md)**

This document covers installing `com0com`, creating virtual null-modem pairs, and configuring SerialBroker to use them for development and testing.

---

## USB Hot-Unplug and Backpressure Lag

### Understanding `Reconnecting` exponential backoff

When a USB serial adapter is unplugged while a session is active, SerialBroker detects the disconnection and enters a **reconnecting** state. It uses exponential backoff to avoid hammering the system with rapid reconnection attempts:

- The initial retry delay is short.
- Each subsequent failed attempt doubles the delay (up to a configured maximum).
- Once the device is reconnected, the next retry succeeds and the session resumes.

You will see log entries like `Reconnecting` during this period. This is normal behavior — simply plug the device back in and the session will recover automatically.

### Understanding `BackpressureDropped`

If the consumer of SerialBroker's output cannot keep up with the incoming data rate, the internal broadcast channel fills up. When this happens, SerialBroker drops messages and logs a `BackpressureDropped` event rather than blocking the serial read thread (which would cause further lag and potential data loss at the hardware level).

Common causes:

- A slow downstream consumer (e.g., a WebSocket client on a congested network)
- Very high baud rates with large data volumes
- System under heavy CPU load

### Tuning `rx_broadcast_capacity` and `max_chunk_bytes`

If you are experiencing `BackpressureDropped` events, consider adjusting these configuration parameters:

| Parameter | Effect | Guidance |
|---|---|---|
| `rx_broadcast_capacity` | Number of messages buffered in the broadcast channel before dropping begins. | Increase if your consumer is occasionally slow but generally keeps up. A larger buffer absorbs bursts. |
| `max_chunk_bytes` | Maximum size of each chunk emitted to consumers. | Decrease to reduce per-message overhead if you are sending large frames. Increase if your consumer benefits from fewer, larger messages. |

Example configuration adjustment:

```toml
[session]
rx_broadcast_capacity = 256
max_chunk_bytes = 8192
```

> **Tip:** If you consistently see `BackpressureDropped` even after increasing `rx_broadcast_capacity`, the bottleneck is likely in your consumer. Profile the downstream processing pipeline to identify the slow path.

---

## Submitting Bug Reports

When filing a GitHub issue, include a diagnostic bundle to help maintainers reproduce and diagnose the problem.

### Generating a diagnostic bundle

Run:

```bash
broker-cli doctor --export-bundle diag.json
```

This produces a `diag.json` file containing:

- **System information** — OS, architecture, contract version
- **Diagnostic checks** — cache directory writability, session lock status, serial permissions, discovered ports
- **Recent logs** — up to the last 500 log lines from the current session

### Automatic redaction

The diagnostic bundle automatically redacts sensitive data before writing to disk. The following patterns are replaced with `[REDACTED]`:

| Pattern | Example before | Example after |
|---|---|---|
| `AUTH <token>` | `AUTH supersecret123` | `AUTH [REDACTED]` |
| `token=<value>` | `token=abc456` | `token=[REDACTED]` |
| `token: <value>` | `token: xyz789` | `token: [REDACTED]` |

This means it is safe to attach `diag.json` to public GitHub issues without leaking credentials.

### What to include in your bug report

1. The `diag.json` file (attach directly to the issue)
2. Steps to reproduce the problem
3. Expected vs. actual behavior
4. SerialBroker version (`broker-cli --version`)
5. Your operating system and serial adapter model (if relevant)
