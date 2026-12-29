//! Unix PTY virtual serial port bridge (`VirtualPortKind::UnixPty`).
//!
//! Creates a pseudo-terminal pair (`posix_openpt` / `grantpt` / `unlockpt`),
//! configures the slave in raw mode, keeps a standby slave fd open to prevent
//! spurious `EIO`/HUP when no external consumer is attached, optionally creates
//! a user-friendly symlink (e.g. `/tmp/ttyV-<id>`), and bridges RX/TX with
//! `BrokerHandle` via non-blocking `AsyncFd`.

#[cfg(unix)]
use crate::engine::BrokerHandle;
#[cfg(unix)]
use crate::protocol::{BrokerCommand, BrokerError, BrokerEvent, VirtualPortSpec};
#[cfg(unix)]
use bytes::Bytes;
#[cfg(unix)]
use std::ffi::CStr;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use tokio::io::unix::AsyncFd;
#[cfg(unix)]
use tokio::sync::watch;

/// Metadata returned when a Unix PTY virtual port is opened.
#[cfg(unix)]
pub struct PtyBridgeHandle {
    pub slave_path: PathBuf,
    pub symlink_path: Option<PathBuf>,
    pub task: tokio::task::JoinHandle<()>,
}

/// Open a Unix PTY pair, optionally create `symlink_path`, and spawn the async bridge task.
#[cfg(unix)]
pub fn spawn_unix_pty(
    spec: VirtualPortSpec,
    symlink_path: Option<String>,
    handle: BrokerHandle,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<PtyBridgeHandle, BrokerError> {
    let (master_fd, slave_fd, slave_path) = open_raw_pty_pair()?;

    // Optional symlink (e.g. /tmp/ttyV-<id>)
    let resolved_symlink = if let Some(ref sym) = symlink_path {
        let trimmed = sym.trim();
        if !trimmed.is_empty() {
            let link = PathBuf::from(trimmed);
            if let Some(parent) = link.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            if link.symlink_metadata().is_ok() {
                // If an existing symlink still points to a live PTY slave, do not steal it
                // from another running SerialBroker instance.
                if link.exists() {
                    return Err(BrokerError::InvalidConfig(format!(
                        "PTY symlink '{}' is already in use by another instance",
                        link.display()
                    )));
                }
                let _ = std::fs::remove_file(&link);
            }
            std::os::unix::fs::symlink(&slave_path, &link)?;
            Some(link)
        } else {
            None
        }
    } else {
        None
    };

    // Set master fd to non-blocking for tokio AsyncFd
    set_nonblocking(master_fd.as_raw_fd())?;

    let client_id = next_pty_client_id();
    let read_only = spec.read_only;
    let port_id = spec.id.clone();

    let task = tokio::spawn(async move {
        // Keep standby slave fd alive for the entire lifetime of the PTY bridge
        let _keep_slave_open = slave_fd;
        if let Err(e) = run_pty_bridge(master_fd, handle, client_id, read_only, shutdown_rx).await {
            tracing::warn!(port_id = %port_id, error = %e, "Unix PTY bridge exited with error");
        }
    });

    Ok(PtyBridgeHandle {
        slave_path,
        symlink_path: resolved_symlink,
        task,
    })
}

#[cfg(unix)]
fn next_pty_client_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PTY_CLIENT_ID: AtomicU64 = AtomicU64::new(100_000);
    PTY_CLIENT_ID.fetch_add(1, Ordering::Relaxed)
}

#[cfg(unix)]
fn open_raw_pty_pair() -> Result<(OwnedFd, OwnedFd, PathBuf), BrokerError> {
    unsafe {
        let master_raw = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if master_raw < 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
        let master = OwnedFd::from_raw_fd(master_raw);

        if libc::grantpt(master.as_raw_fd()) != 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
        if libc::unlockpt(master.as_raw_fd()) != 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }

        let slave_name = get_ptsname(master.as_raw_fd())?;
        let slave_cstr = std::ffi::CString::new(slave_name.as_bytes()).map_err(|_| {
            BrokerError::Transport("PTY slave path contained interior NUL".to_string())
        })?;
        let slave_raw = libc::open(slave_cstr.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if slave_raw < 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
        let slave = OwnedFd::from_raw_fd(slave_raw);

        // Configure slave in raw mode so line discipline doesn't mangle binary/ANSI traffic
        let mut termios: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(slave.as_raw_fd(), &mut termios) == 0 {
            libc::cfmakeraw(&mut termios);
            let _ = libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &termios);
        }

        // Allow current user (and group if desired) R/W on the slave pts node
        let _ = std::fs::set_permissions(
            Path::new(&slave_name),
            std::os::unix::fs::PermissionsExt::from_mode(0o660),
        );

        Ok((master, slave, PathBuf::from(slave_name)))
    }
}

#[cfg(unix)]
fn get_ptsname(master_fd: RawFd) -> Result<String, BrokerError> {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut buf = [0u8; 256];
        let rc = libc::ptsname_r(master_fd, buf.as_mut_ptr() as *mut libc::c_char, buf.len());
        if rc != 0 {
            return Err(BrokerError::Io(io::Error::from_raw_os_error(rc)));
        }
        let cstr = CStr::from_ptr(buf.as_ptr() as *const libc::c_char);
        Ok(cstr.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    unsafe {
        let ptr = libc::ptsname(master_fd);
        if ptr.is_null() {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
        let cstr = CStr::from_ptr(ptr);
        Ok(cstr.to_string_lossy().into_owned())
    }
}

#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> Result<(), BrokerError> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(BrokerError::Io(io::Error::last_os_error()));
        }
    }
    Ok(())
}

/// Maximum time to wait for a PTY slave consumer to drain kernel buffers before
/// dropping an RX chunk under backpressure (prevents permanent bridge/shutdown hangs
/// when no external app is reading the PTY slave).
#[cfg(unix)]
const PTY_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

#[cfg(unix)]
async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    loop {
        if rx.changed().await.is_err() {
            return;
        }
        if *rx.borrow() {
            return;
        }
    }
}

#[cfg(unix)]
async fn run_pty_bridge(
    master_fd: OwnedFd,
    handle: BrokerHandle,
    client_id: u64,
    read_only: bool,
    mut shutdown_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    if *shutdown_rx.borrow() {
        return Ok(());
    }
    // SAFETY: `master_fd` is an OwnedFd exclusively owned by this AsyncFd.
    let async_fd = unsafe { AsyncFd::register(master_fd) }?;
    let mut subscriber = handle.subscribe();
    let mut read_buf = [0u8; 4096];

    loop {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => {
                break;
            }
            event = subscriber.recv() => {
                let Some(event) = event else { break; };
                if let BrokerEvent::RxData { payload, .. } = event {
                    if write_bounded_async(&async_fd, &payload, &mut shutdown_rx).await? {
                        break;
                    }
                }
            }
            guard_res = async_fd.readable() => {
                let mut guard = guard_res?;
                match guard.try_io(|inner| {
                    let n = unsafe {
                        libc::read(
                            inner.as_raw_fd(),
                            read_buf.as_mut_ptr() as *mut libc::c_void,
                            read_buf.len(),
                        )
                    };
                    if n < 0 {
                        Err(io::Error::last_os_error())
                    } else {
                        Ok(n as usize)
                    }
                }) {
                    Ok(Ok(0)) => {
                        tokio::select! {
                            _ = wait_for_shutdown(&mut shutdown_rx) => break,
                            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                        }
                    }
                    Ok(Ok(n)) => {
                        if !read_only {
                            let payload = Bytes::copy_from_slice(&read_buf[..n]);
                            let _ = handle.try_send_command(BrokerCommand::Write {
                                client_id,
                                payload,
                            });
                        }
                    }
                    Ok(Err(e)) if e.raw_os_error() == Some(libc::EIO) => {
                        // Transient EIO if a slave closed; standby slave keeps PTY alive
                        tokio::select! {
                            _ = wait_for_shutdown(&mut shutdown_rx) => break,
                            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
                        }
                    }
                    Ok(Err(e)) => return Err(e),
                    Err(_would_block) => continue,
                }
            }
        }
    }

    Ok(())
}

/// Write `data` to the PTY master without ever hanging on a full kernel buffer or
/// stalling shutdown. Returns `Ok(true)` if shutdown was requested during the write.
#[cfg(unix)]
async fn write_bounded_async(
    async_fd: &AsyncFd<OwnedFd>,
    mut data: &[u8],
    shutdown_rx: &mut watch::Receiver<bool>,
) -> io::Result<bool> {
    let deadline = tokio::time::Instant::now() + PTY_WRITE_TIMEOUT;
    while !data.is_empty() {
        let mut guard = tokio::select! {
            biased;
            _ = wait_for_shutdown(shutdown_rx) => return Ok(true),
            _ = tokio::time::sleep_until(deadline) => {
                tracing::debug!(
                    dropped_bytes = data.len(),
                    "PTY kernel buffer full (no active reader); dropping RX chunk"
                );
                return Ok(false);
            }
            res = async_fd.writable() => res?,
        };
        match guard.try_io(|inner| {
            let n = unsafe {
                libc::write(
                    inner.as_raw_fd(),
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                )
            };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        }) {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => data = &data[n..],
            Ok(Err(e)) if e.raw_os_error() == Some(libc::EIO) => break,
            Ok(Err(e)) => return Err(e),
            Err(_would_block) => continue,
        }
    }
    Ok(false)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::engine::{BrokerEngine, ReconnectPolicy};
    use crate::protocol::{PortConfig, VirtualPortKind};
    use crate::transport::mock::{MockSerialConfig, MockSerialDriver};
    use std::io::{Read, Write};

    #[tokio::test]
    async fn unix_pty_loopback_tx_and_rx() {
        let mock_cfg = MockSerialConfig {
            port_name: "mock-pty".to_string(),
            baud_rate: 115_200,
            loopback: true,
            ..MockSerialConfig::default()
        };
        let (driver, _mock_handle) = MockSerialDriver::pair(mock_cfg).unwrap();
        let port_cfg = PortConfig {
            port_name: "mock-pty".to_string(),
            ..PortConfig::default()
        };
        let (handle, engine_task) =
            BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default()).unwrap();

        let sym_path = std::env::temp_dir().join(format!("sb-ttyV-test-{}", std::process::id()));
        let spec = VirtualPortSpec {
            id: "pty-test".to_string(),
            kind: VirtualPortKind::UnixPty {
                symlink_path: Some(sym_path.display().to_string()),
            },
            read_only: false,
        };
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let bridge = spawn_unix_pty(
            spec,
            Some(sym_path.display().to_string()),
            handle.clone(),
            shutdown_rx,
        )
        .expect("PTY bridge should start");

        assert!(sym_path.exists());

        // Open the symlink like picocom/minicom would, write bytes, and read loopback echo!
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&sym_path)
            .expect("open PTY symlink");
        f.write_all(b"hello-pty\n").unwrap();
        f.flush().unwrap();

        let mut buf = [0u8; 32];
        let n = tokio::task::spawn_blocking(move || f.read(&mut buf).map(|n| (n, buf)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&n.1[..n.0], b"hello-pty\n");

        let _ = shutdown_tx.send(true);
        let _ = bridge.task.await;
        let _ = std::fs::remove_file(&sym_path);
        let _ = handle.shutdown().await;
        let _ = engine_task.await;
    }

    #[tokio::test]
    async fn unix_pty_shutdown_never_hangs_when_no_reader_drains_buffer() {
        let mock_cfg = MockSerialConfig {
            port_name: "mock-pty-full".to_string(),
            baud_rate: 115_200,
            loopback: false,
            rx_buffer_capacity: 128 * 1024,
            ..MockSerialConfig::default()
        };
        let (driver, mock_handle) = MockSerialDriver::pair(mock_cfg).unwrap();
        let port_cfg = PortConfig {
            port_name: "mock-pty-full".to_string(),
            ..PortConfig::default()
        };
        let (handle, engine_task) =
            BrokerEngine::spawn(port_cfg, driver, ReconnectPolicy::default()).unwrap();

        let sym_path =
            std::env::temp_dir().join(format!("sb-ttyV-full-test-{}", std::process::id()));
        let spec = VirtualPortSpec {
            id: "pty-full-test".to_string(),
            kind: VirtualPortKind::UnixPty {
                symlink_path: Some(sym_path.display().to_string()),
            },
            read_only: false,
        };
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let bridge = spawn_unix_pty(
            spec,
            Some(sym_path.display().to_string()),
            handle.clone(),
            shutdown_rx,
        )
        .expect("PTY bridge should start");

        // Flood >64 KB with NO reader attached to fill the kernel PTY buffer completely.
        let chunk = vec![b'A'; 4096];
        for _ in 0..20 {
            let _ = mock_handle.inject_rx(&chunk);
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // Shutdown must complete promptly without deadlocking on the full PTY buffer.
        let _ = shutdown_tx.send(true);
        let join_res =
            tokio::time::timeout(std::time::Duration::from_millis(500), bridge.task).await;
        assert!(
            join_res.is_ok(),
            "PTY bridge must shut down cleanly even when no reader is draining the slave"
        );

        let _ = std::fs::remove_file(&sym_path);
        let _ = handle.shutdown().await;
        let _ = engine_task.await;
    }
}
