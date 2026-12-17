use broker_core::platform::SessionGuard;
use broker_core::protocol::ErrorCode;
use std::fs;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Self-invoking child test: acquires a session, registers a resource, signals READY,
/// then sleeps indefinitely so the parent can SIGKILL it.
///
/// Returns immediately (no-op) when `SB_CHAOS_LOCK` or `SB_CHAOS_RES` are unset,
/// so that normal `cargo test` runs pass instantly.
#[test]
fn chaos_child_hold_session() {
    let lock_path = match std::env::var_os("SB_CHAOS_LOCK") {
        Some(p) => PathBuf::from(p),
        None => return,
    };
    let res_path = match std::env::var_os("SB_CHAOS_RES") {
        Some(p) => PathBuf::from(p),
        None => return,
    };

    // Acquire session guard (will create lockfile)
    let mut guard = SessionGuard::acquire_at(lock_path, "mock0").expect("child: acquire session");

    // Create the resource file
    fs::write(&res_path, b"orphan-socket-stub").expect("child: write resource file");

    // Register it so it appears in the lockfile metadata
    guard
        .register_resource(res_path)
        .expect("child: register resource");

    // Signal the parent that we are ready to be killed
    println!("READY");
    std::io::stdout().flush().expect("child: flush stdout");

    // Sleep forever — we expect to be abruptly killed by the parent
    std::thread::sleep(std::time::Duration::from_secs(60));
}

/// Main chaos test: spawns a child process that holds a session, kills it abruptly
/// (SIGKILL / TerminateProcess), then verifies that the next `SessionGuard::acquire_at`
/// recovers the stale session and cleans up orphan resources — leaving zero orphans.
#[test]
fn gate2_sigkill_leaves_zero_orphans_on_next_launch() {
    // ── 1. Create a unique temp directory ────────────────────────────────────
    let dir = std::env::temp_dir().join(format!(
        "serialbroker_gate2_chaos_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos(),
    ));
    fs::create_dir_all(&dir).expect("create temp dir");

    let lock_path = dir.join("session.lock");
    let res_path = dir.join("orphan_pty_stub");

    // ── 2. Spawn the child test process ──────────────────────────────────────
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args(["--exact", "chaos_child_hold_session", "--nocapture"])
        .env("SB_CHAOS_LOCK", &lock_path)
        .env("SB_CHAOS_RES", &res_path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn child process");

    // ── 3. Wait for the child to print "READY" ───────────────────────────────
    let stdout = child.stdout.take().expect("take child stdout");
    let reader = std::io::BufReader::new(stdout);
    let mut found_ready = false;
    for line in reader.lines() {
        let line = line.expect("read child stdout line");
        if line.trim() == "READY" {
            found_ready = true;
            break;
        }
    }
    assert!(
        found_ready,
        "child process never printed READY — test harness may not support \
         self-invoking child tests"
    );

    // ── 4. Abruptly kill the child (Drop will NOT run) ──────────────────────
    child.kill().expect("kill child");
    let _ = child.wait();

    // ── 5. Assert lock and resource still exist (proof Drop did NOT run) ────
    assert!(
        lock_path.exists(),
        "lockfile should still exist after abrupt kill (Drop did not run)"
    );
    assert!(
        res_path.exists(),
        "resource file should still exist after abrupt kill (Drop did not run)"
    );

    // ── 6. Recover stale session — should auto-clean orphan resources ───────
    let guard =
        SessionGuard::acquire_at(lock_path.clone(), "mock0").expect("recover stale session");

    assert!(
        guard.recovered_stale_session(),
        "guard should report stale session recovery"
    );
    assert!(
        !res_path.exists(),
        "stale resource should be automatically cleaned up on recovery"
    );

    // ── 7. Drop guard — lockfile should be removed ──────────────────────────
    drop(guard);
    assert!(
        !lock_path.exists(),
        "lockfile should be removed after guard drop (zero orphan locks)"
    );

    // ── 8. Cleanup temp directory ───────────────────────────────────────────
    let _ = fs::remove_dir_all(&dir);
}

/// Verifies that a second `SessionGuard::acquire_at` is rejected while the first
/// guard is still alive (its PID is recorded in the lockfile and is still running).
#[test]
fn active_session_lock_blocks_second_instance() {
    let dir = std::env::temp_dir().join(format!(
        "serialbroker_gate2_block_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos(),
    ));
    fs::create_dir_all(&dir).expect("create temp dir");

    let lock_path = dir.join("session.lock");

    // First guard holds the lock
    let _guard =
        SessionGuard::acquire_at(lock_path.clone(), "mock0").expect("first acquire should succeed");

    // Second acquire must fail because the first guard's PID is still alive
    let result = SessionGuard::acquire_at(lock_path.clone(), "mock0");
    assert!(
        result.is_err(),
        "second acquire should fail while first guard is alive"
    );

    // Verify the error maps to a sensible ErrorCode
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("second acquire should fail while first guard is alive"),
    };
    let code = err.code();
    assert!(
        code == ErrorCode::Transport || code == ErrorCode::Io,
        "expected Transport or Io error code, got {:?}",
        code,
    );

    // Drop guard and verify lock is released
    drop(_guard);
    assert!(
        !lock_path.exists(),
        "lockfile should be removed after guard drop"
    );

    // Cleanup
    let _ = fs::remove_dir_all(&dir);
}

/// Verifies that a clean `Drop` of `SessionGuard` removes both the lockfile and
/// all registered resource files.
#[test]
fn clean_drop_removes_lock_and_resources() {
    let dir = std::env::temp_dir().join(format!(
        "serialbroker_gate2_clean_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos(),
    ));
    fs::create_dir_all(&dir).expect("create temp dir");

    let lock_path = dir.join("session.lock");
    let res1 = dir.join("resource_1.dat");
    let res2 = dir.join("resource_2.dat");

    // Create resource files
    fs::write(&res1, b"payload-1").expect("write resource 1");
    fs::write(&res2, b"payload-2").expect("write resource 2");

    {
        let mut guard =
            SessionGuard::acquire_at(lock_path.clone(), "mock0").expect("acquire session");
        assert!(!guard.recovered_stale_session());

        guard
            .register_resource(res1.clone())
            .expect("register resource 1");
        guard
            .register_resource(res2.clone())
            .expect("register resource 2");

        // While guard is alive, everything should exist
        assert!(lock_path.exists());
        assert!(res1.exists());
        assert!(res2.exists());
    }

    // After guard is dropped, everything should be cleaned up
    assert!(
        !lock_path.exists(),
        "lockfile should be removed after clean drop"
    );
    assert!(
        !res1.exists(),
        "resource 1 should be removed after clean drop"
    );
    assert!(
        !res2.exists(),
        "resource 2 should be removed after clean drop"
    );

    // Cleanup
    let _ = fs::remove_dir_all(&dir);
}
