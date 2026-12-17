# Windows SerialBroker — Virtual COM Port Integration Guide
> **Audience:** Windows users who need legacy COM-port applications to share a physical serial port through SerialBroker.

---

## 1. Why SerialBroker v1.0 Does Not Ship a Custom Windows Virtual COM Driver

SerialBroker v1.0 intentionally **does not** include a custom Windows kernel-mode virtual COM port driver. This is a deliberate architectural decision driven by three factors:

| Concern | Detail |
|---|---|
| **WHQL signing cost** | Windows kernel drivers must pass WHQL (Windows Hardware Quality Labs) certification or obtain an Attestation signature through Microsoft's Partner Center. This requires a verified EV code-signing certificate, HLK test suites, and ongoing submission fees — costs that are disproportionate for a v1.0 open-source tool. |
| **Maintenance overhead** | Kernel drivers must be re-validated against every major Windows update (feature releases, cumulative patches). A single regression can cause system-wide instability, turning routine maintenance into an endless compliance cycle. |
| **Kernel stability risk** | A buggy kernel driver can trigger a Blue Screen of Death (BSOD), corrupting user data and requiring a forced reboot. User-space alternatives eliminate this class of failure entirely. |

Instead, SerialBroker v1.0 uses **user-space IPC mechanisms** as the primary path and provides documented integration with the community-maintained [`com0com`](https://com0com.sourceforge.net/) virtual port pair driver for legacy applications that strictly require a `COMx` device name.

---

## 2. Primary Windows IPC: TCP Loopback

The recommended way for Windows consumers to receive serial data from SerialBroker is via the built-in **TCP Loopback** virtual port. This requires no additional drivers or third-party software.

### Configuration

Register a virtual port of kind `TcpLoopback` bound **strictly to `127.0.0.1`** (loopback only — never `0.0.0.0`):

```toml
# broker.toml (example)
[physical_port]
port_name = "COM3"
baud_rate = 115200

[[virtual_ports]]
id = "consumer-1"
kind = "TcpLoopback"
port = 9100
read_only = true
```

Or via the CLI:

```powershell
broker-cli up --port COM3 --baud 115200 --virtual tcp-loopback:9100
```

### How It Works

1. SerialBroker opens the physical `COM3` port and begins reading.
2. A TCP server listens on `127.0.0.1:9100`.
3. Any local application can connect to `127.0.0.1:9100` as a TCP client and receive the serial data stream.
4. Writes from the TCP client are forwarded to the physical port (if the virtual port is not `read_only`).

### Connecting from a Consumer Application

Any language or framework that supports TCP sockets can consume the stream:

```python
import socket

sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.connect(("127.0.0.1", 9100))
data = sock.recv(4096)
print(data)
sock.close()
```

> **Security:** The TCP listener binds exclusively to `127.0.0.1`. It is **not reachable** from the network. See [Section 4](#4-security-notes) for optional token-based authentication.

---

## 3. Legacy COM-Only App Integration via `com0com` + `hub4com`

Some legacy Windows applications (industrial HMI software, older terminal emulators, proprietary diagnostic tools) can only communicate through a named `COMx` serial port. They cannot open TCP sockets. For these cases, you can bridge SerialBroker's TCP Loopback to a virtual COM port pair using two free, community-maintained tools:

- **[com0com](https://com0com.sourceforge.net/)** — creates virtual null-modem COM port pairs (e.g., `COM10 ↔ COM11`).
- **[hub4com](https://www.14by4.se/hub4com/)** — bridges data between a TCP socket and a COM port.

### 3.1 Install `com0com`

1. Download the signed installer from the [com0com releases page](https://com0com.sourceforge.net/#download).
2. Run the installer. If Windows SmartScreen appears, click **More info → Run anyway** (the binary is open-source but may not carry an Authenticode signature on all builds).
3. After installation, open **com0com Setup** (Start Menu → com0com → com0com Setup).
4. Create a virtual port pair:
   - Click **Add Adapter** → **Add Pair**.
   - You will see a pair like `CNCA0 ↔ CNCB0`.
   - Assign friendly COM numbers if desired (e.g., map `CNCA0` → `COM10` and `CNCB0` → `COM11`).
5. Click **Save** and close the setup utility. The virtual pair is now active in Device Manager under **Ports (COM & LPT)**.

> **Tip:** You can verify the pair exists by running `mode` in Command Prompt — it should list `COM10` and `COM11`.

### 3.2 Start SerialBroker with TCP Loopback

Start SerialBroker on the physical port and expose a TCP Loopback virtual port:

```powershell
broker-cli up --port COM3 --baud 115200 --virtual tcp-loopback:9100
```

SerialBroker now owns the physical `COM3` port and serves its data on `127.0.0.1:9100`.

### 3.3 Bridge TCP Loopback to the Virtual COM Pair with `hub4com`

Use `hub4com` to connect `127.0.0.1:9100` to one end of the `com0com` pair (`CNCB0` / `COM11`):

```powershell
hub4com --baud=115200 \\.\CNCB0 --route=All:All 127.0.0.1:9100
```

**What this does:**

| Component | Role |
|---|---|
| `\\.\CNCB0` (`COM11`) | One end of the virtual pair — `hub4com` reads from and writes to this COM port. |
| `127.0.0.1:9100` | SerialBroker's TCP Loopback endpoint. |
| `--route=All:All` | Bidirectional: data flows both from SerialBroker → legacy app and from legacy app → SerialBroker. |
| `--baud=115200` | Must match the baud rate configured in SerialBroker's physical port. |

### 3.4 Point Your Legacy App at the Other End

Open your legacy application's serial port configuration and select **`COM10`** (the other end of the `com0com` pair, `CNCA0`).

### Data Flow Summary

```
┌──────────────┐     ┌───────────────┐     ┌──────────┐     ┌──────────────┐     ┌──────────────┐
│ Physical HW  │────▶│  COM3         │────▶│ Serial   │────▶│ 127.0.0.1:   │────▶│ hub4com      │
│ (device)     │     │ (physical)    │     │ Broker   │     │ 9100 (TCP)   │     │              │
└──────────────┘     └───────────────┘     └──────────┘     └──────────────┘     └──────┬───────┘
                                                                                         │
                                                                              ┌──────────▼───────┐
                                                                              │ CNCB0 / COM11    │
                                                                              │ (com0com pair)   │
                                                                              └──────────┬───────┘
                                                                                         │
                                                                              ┌──────────▼───────┐
                                                                              │ CNCA0 / COM10    │
                                                                              │ (legacy app)     │
                                                                              └──────────────────┘
```

### 3.5 Teardown

When you are done:

1. Stop `hub4com` (`Ctrl+C` in its terminal window).
2. Stop SerialBroker (`Ctrl+C` or `broker-cli down`).
3. Optionally remove the `com0com` pair via **com0com Setup** if you no longer need it.

---

## 4. Security Notes

### 4.1 Loopback-Only Binding

Both SerialBroker's `TcpLoopback` and `hub4com` must be bound **strictly to `127.0.0.1`**. Never bind to `0.0.0.0` or a routable interface address. This ensures:

- No external host on the network can connect to the serial data stream.
- The attack surface is limited to processes running on the same machine.

### 4.2 Optional Token Authentication (`IpcAuthPolicy`)

For environments where multiple users share a workstation or where additional access control is required, SerialBroker supports an optional **session token** on TCP Loopback endpoints:

```toml
[[virtual_ports]]
id = "secure-consumer"
kind = "TcpLoopback"
port = 9100
read_only = true

[virtual_ports.auth]
policy = "Token"
token = "a1b2c3d4-e5f6-7890-abcd-ef1234567890"
```

When token auth is enabled, the consumer must send the token as the first message after connecting. SerialBroker will reject the connection if the token does not match.

> **Note:** `hub4com` does not natively support application-layer token handshakes. If you need token auth with `com0com`, place a lightweight TCP proxy (e.g., a small script) between `hub4com` and SerialBroker that injects the token on connect.

### 4.3 File and Process Permissions

- SerialBroker's session lock file and Unix socket (on WSL/interoperability scenarios) use `0700` permissions.
- On native Windows, named pipes (if used) inherit the current user's ACL — only the launching user and administrators can access them.

---

## 5. Troubleshooting

### 5.1 COM Port Numbers Greater Than COM9

Windows has a legacy limitation: COM ports numbered **10 and above** cannot be referenced by the simple name `COM10` in all APIs. Some older applications and command-line tools require the **`\\.\` prefix**:

| Syntax | Example | Works With |
|---|---|---|
| Simple name | `COM10` | Most modern applications, .NET `SerialPort`, PowerShell |
| NT device path | `\\.\COM10` | Win32 API (`CreateFile`), `hub4com`, `com0com`, some legacy tools |

**If your legacy app cannot open `COM10`:**

1. Try using `\\.\COM10` instead of `COM10`.
2. If the app has a hardcoded COM port field, check whether it accepts the `\\.\` prefix.
3. As a last resort, remap the `com0com` pair to a port number ≤ 9 (e.g., `COM4`) if that number is free.

### 5.2 SmartScreen Warning for Unsigned Binaries

When running `com0com` or `hub4com` for the first time, Windows SmartScreen may display:

> *"Windows protected your PC — Microsoft Defender SmartScreen prevented an unrecognized app from starting."*

This occurs because community builds of these open-source tools may not carry a valid Authenticode signature.

**To proceed:**

1. Click **More info**.
2. Click **Run anyway**.

**To avoid the warning entirely:**

- Build `com0com` and `hub4com` from source and sign the resulting binaries with your own code-signing certificate.
- Or deploy via a managed software distribution channel (e.g., Intune, SCCM) that pre-approves the binaries.

> **Note:** SerialBroker's own `.msi` installer is Authenticode-signed. SmartScreen warnings should **not** appear for SerialBroker itself — only for third-party tools like `com0com`.

### 5.3 Port Already in Use

If SerialBroker fails to open `COM3` with a "port busy" error:

1. Check if another application (e.g., a previous SerialBroker session, a terminal emulator) is holding the port: `handle.exe -a -nobanner COM3` (from Sysinternals).
2. Run `broker-cli doctor` to get an automated diagnostic of port availability, driver status, and permission issues.
3. Ensure no stale `com0com` adapter is mapped to the same COM number.

### 5.4 `hub4com` Disconnects Immediately

If `hub4com` exits right after starting:

1. Verify SerialBroker is running and listening on the expected port: `netstat -an | findstr 9100`.
2. Confirm the `com0com` pair name matches what you passed to `hub4com` (check Device Manager or `com0com Setup`).
3. Ensure the baud rate in `hub4com --baud=...` matches SerialBroker's configured baud rate.

### 5.5 Data Not Appearing in Legacy App

1. Confirm the data flow direction: `hub4com --route=All:All` enables bidirectional routing. If you only need one direction, use `--route=All:None` or `--route=None:All`.
2. Check that the legacy app is opening the **correct end** of the `com0com` pair (e.g., `COM10`, not `COM11`).
3. Use a terminal emulator (e.g., PuTTY) on `COM10` to verify data is flowing before testing the legacy app.

---

## Quick Reference Card

| Step | Command / Action |
|---|---|
| Start SerialBroker | `broker-cli up --port COM3 --baud 115200 --virtual tcp-loopback:9100` |
| Install com0com | Run signed installer → create pair `CNCA0 ↔ CNCB0` → assign `COM10` / `COM11` |
| Bridge with hub4com | `hub4com --baud=115200 \\.\CNCB0 --route=All:All 127.0.0.1:9100` |
| Legacy app opens | `COM10` (or `\\.\COM10` for Win32 API tools) |
| Verify TCP listener | `netstat -an \| findstr 9100` |
| Diagnose issues | `broker-cli doctor` |
