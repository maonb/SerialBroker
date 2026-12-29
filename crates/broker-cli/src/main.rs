//! `broker-cli`: the operator-facing worker app and QA harness for SerialBroker.
//!
//! This binary is a thin, testable shell around the frozen v1.0 contract exposed by
//! `broker-core`. All validation and serialization logic lives in small helper
//! functions so that it can be exercised by unit tests without spawning a process.

use std::process::ExitCode;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use broker_core::{
    export_diagnostic_bundle, run_diagnostics, scan_os_ports, BrokerCommand, BrokerEngine,
    BrokerError, BrokerEvent, DiagnosticSeverity, FramingMode, MockSerialConfig, MockSerialDriver,
    PortConfig, ReconnectPolicy, SessionGuard, TokioSerialTransport, CONTRACT_VERSION,
};
use bytes::Bytes;
use clap::{Args, Parser, Subcommand};

/// Payload exchanged during the zero-hardware mock loopback smoke session.
const MOCK_PING_PAYLOAD: &[u8] = b"SERIALBROKER_PING\n";

/// Global atomic counter used to produce unique lock paths for parallel test invocations.
static LOCK_COUNTER: AtomicU32 = AtomicU32::new(0);

/// SerialBroker command line interface.
#[derive(Debug, Parser)]
#[command(
    name = "serialbroker",
    version,
    about = "Cross-platform high-throughput UART/Serial multiplexer CLI",
    long_about = "Operator CLI for SerialBroker. Lets humans, scripts, and AI agents share a single physical serial port safely via the frozen v1.0 broker-core contract."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

/// Top level subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Bring the broker up against a physical or mock serial port.
    Up(UpArgs),
    /// List available (or mock) serial ports.
    ListPorts,
    /// Print the Phase 1 diagnostic checklist.
    Doctor(DoctorArgs),
    /// Emit a validated `PortConfig` as pretty JSON.
    ExportConfig(ExportConfigArgs),
}

/// Arguments for the `up` subcommand.
#[derive(Debug, Args, Clone, PartialEq, Eq)]
pub struct UpArgs {
    /// Device path of the serial port.
    #[arg(long, default_value = "/dev/ttyUSB0", value_name = "PORT")]
    pub port: String,

    /// Baud rate in bits per second.
    #[arg(long, default_value_t = 115_200, value_name = "BAUD")]
    pub baud: u32,

    /// Run a `MockSerialDriver` loopback smoke session with zero hardware.
    #[arg(long)]
    pub mock: bool,
}

/// Arguments for the `doctor` subcommand.
#[derive(Debug, Args, Clone, PartialEq, Eq)]
pub struct DoctorArgs {
    /// Export a diagnostic bundle to the given path.
    #[arg(long, value_name = "PATH")]
    pub export_bundle: Option<std::path::PathBuf>,
}

/// Arguments for the `export-config` subcommand.
#[derive(Debug, Args, Clone, PartialEq, Eq)]
pub struct ExportConfigArgs {
    /// Device path of the serial port.
    #[arg(long, default_value = "/dev/ttyUSB0", value_name = "PORT")]
    pub port: String,

    /// Baud rate in bits per second.
    #[arg(long, default_value_t = 115_200, value_name = "BAUD")]
    pub baud: u32,

    /// Wire framing mode: `raw`, `line`, `cobs`, or `length-prefix`.
    #[arg(long, default_value = "raw", value_name = "FRAMING")]
    pub framing: String,
}

/// Map a user supplied framing keyword onto the frozen `FramingMode` contract type.
///
/// The keyword set is intentionally small: v1.0 explicitly excludes full protocol
/// analyzer features, so only the four wire framings are accepted.
pub fn parse_framing(input: &str) -> Result<FramingMode, BrokerError> {
    let normalized = input.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "raw" => Ok(FramingMode::Raw),
        "line" => Ok(FramingMode::Line { delimiter: b'\n' }),
        "cobs" => Ok(FramingMode::Cobs),
        "length-prefix" | "length_prefix" | "lengthprefix" => {
            Ok(FramingMode::LengthPrefix { header_bytes: 2 })
        }
        other => Err(BrokerError::InvalidConfig(format!(
            "unsupported framing mode '{other}' (expected one of: raw, line, cobs, length-prefix)"
        ))),
    }
}

/// Build a `PortConfig` from CLI primitives and validate it through the core contract.
pub fn build_port_config(
    port: &str,
    baud: u32,
    framing: FramingMode,
) -> Result<PortConfig, BrokerError> {
    let cfg = PortConfig {
        port_name: port.trim().to_string(),
        baud_rate: baud,
        framing,
        ..PortConfig::default()
    };
    cfg.validate()?;
    Ok(cfg)
}

/// Validate a `PortConfig` and render it as pretty printed JSON.
pub fn render_export_config(cfg: &PortConfig) -> Result<String, BrokerError> {
    cfg.validate()?;
    serde_json::to_string_pretty(cfg)
        .map_err(|err| BrokerError::Transport(format!("failed to serialize PortConfig: {err}")))
}

/// Run a zero-hardware loopback smoke session and return the total bytes transferred.
///
/// The session acquires a unique [`SessionGuard`], creates a [`MockSerialDriver`] loopback
/// pair, spawns a [`BrokerEngine`], sends [`MOCK_PING_PAYLOAD`] through the engine, waits
/// for the echoed `RxData` event, and shuts down cleanly.
pub async fn run_mock_smoke(port: &str, baud: u32) -> Result<usize, BrokerError> {
    let cfg = build_port_config(port, baud, FramingMode::Raw)?;

    // Acquire a unique session guard using PID + atomic counter to avoid collisions
    // when tests run in parallel.
    let lock_path = std::env::temp_dir().join(format!(
        "session-{}-{}.lock",
        std::process::id(),
        LOCK_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let guard = SessionGuard::acquire_at(lock_path, &cfg.port_name)?;

    // Create loopback mock serial driver pair.
    let mock_cfg = MockSerialConfig {
        port_name: cfg.port_name.clone(),
        baud_rate: cfg.baud_rate,
        loopback: true,
        ..MockSerialConfig::default()
    };
    let (driver, _mock_handle) = MockSerialDriver::pair(mock_cfg)?;

    // Spawn the broker engine with the mock driver.
    let (handle, join_handle) = BrokerEngine::spawn(cfg, driver, ReconnectPolicy::default())?;

    // Subscribe to broker events before sending the command.
    let mut sub = handle.subscribe();

    // Send the ping payload through the engine.
    handle
        .send_command(BrokerCommand::Write {
            client_id: 1,
            payload: Bytes::from_static(MOCK_PING_PAYLOAD),
        })
        .await?;

    // Wait for the loopback echo to arrive as an RxData event.
    let deadline = Duration::from_secs(5);
    loop {
        let event = tokio::time::timeout(deadline, sub.recv())
            .await
            .map_err(|_| {
                BrokerError::Transport("mock smoke session timed out waiting for RxData".into())
            })?
            .ok_or_else(|| {
                BrokerError::Transport("event stream closed before RxData received".into())
            })?;

        if let BrokerEvent::RxData { payload, .. } = &event {
            if payload.as_ref() == MOCK_PING_PAYLOAD {
                break;
            }
        }
    }

    // Shut down the engine and await its completion.
    handle.shutdown().await?;
    join_handle
        .await
        .map_err(|e| BrokerError::Transport(format!("engine join error: {e}")))?
        .map_err(|e| BrokerError::Transport(format!("engine error: {e}")))?;

    // Drop the session guard to release the lock.
    drop(guard);

    Ok(MOCK_PING_PAYLOAD.len() * 2)
}

/// Handle the `up` subcommand.
async fn command_up(args: UpArgs) -> Result<ExitCode, BrokerError> {
    let cfg = build_port_config(&args.port, args.baud, FramingMode::Raw)?;

    if args.mock {
        let transferred = run_mock_smoke(&cfg.port_name, cfg.baud_rate).await?;
        println!("mock smoke session: contract v{CONTRACT_VERSION}");
        println!("mock smoke session: {transferred} bytes transferred over loopback");
        return Ok(ExitCode::SUCCESS);
    }

    // Real hardware path: acquire session guard, open transport, spawn engine.
    let guard = SessionGuard::acquire(&cfg.port_name)?;
    if guard.recovered_stale_session() {
        eprintln!(
            "warning: recovered stale session lock for port {}",
            cfg.port_name
        );
    }

    println!("serialbroker up: contract v{CONTRACT_VERSION}");
    println!(
        "serialbroker up: port={} baud={}",
        cfg.port_name, cfg.baud_rate
    );

    let transport = TokioSerialTransport::open(cfg.clone())?;
    let (handle, mut join_handle) =
        BrokerEngine::spawn(cfg, transport, ReconnectPolicy::default())?;

    println!("serialbroker up: engine spawned, waiting for shutdown signal...");
    let engine_exited_early = tokio::select! {
        res = &mut join_handle => {
            res.map_err(|e| BrokerError::Transport(format!("engine join error: {e}")))?
                .map_err(|e| BrokerError::Transport(format!("engine error: {e}")))?;
            true
        }
        sig = wait_for_shutdown_signal() => {
            sig?;
            false
        }
    };

    if !engine_exited_early {
        let _ = tokio::time::timeout(Duration::from_secs(3), handle.shutdown()).await;
        let abort_handle = join_handle.abort_handle();
        match tokio::time::timeout(Duration::from_secs(3), join_handle).await {
            Ok(res) => {
                res.map_err(|e| BrokerError::Transport(format!("engine join error: {e}")))?
                    .map_err(|e| BrokerError::Transport(format!("engine error: {e}")))?;
            }
            Err(_) => {
                abort_handle.abort();
                eprintln!("warning: broker engine did not stop within 3s; forced abort");
            }
        }
    }

    drop(guard);
    println!("serialbroker up: shutdown complete");
    Ok(ExitCode::SUCCESS)
}

async fn wait_for_shutdown_signal() -> Result<(), BrokerError> {
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|e| BrokerError::Transport(format!("SIGTERM handler error: {e}")))?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => {
                res.map_err(|e| BrokerError::Transport(format!("ctrl-c handler error: {e}")))
            }
            _ = sigterm.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .map_err(|e| BrokerError::Transport(format!("ctrl-c handler error: {e}")))
    }
}

/// Handle the `list-ports` subcommand.
fn command_list_ports() -> Result<ExitCode, BrokerError> {
    println!("serialbroker list-ports: contract v{CONTRACT_VERSION}");
    let ports = scan_os_ports()?;
    if ports.is_empty() {
        println!("  no serial ports discovered");
    } else {
        for port in &ports {
            if let Some(ref stable_id) = port.stable_id {
                println!("  {stable_id}");
            }
            println!("  {} - {}", port.port_name, port.description);
            if let Some(ref hint) = port.adapter_hint {
                println!("    adapter: {hint}");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Handle the `doctor` subcommand.
fn command_doctor(args: DoctorArgs) -> Result<ExitCode, BrokerError> {
    let report = run_diagnostics();

    println!("serialbroker doctor: contract v{}", report.contract_version);
    println!("  platform: {} / {}", report.os, report.arch);

    for check in &report.checks {
        let tag = match check.severity {
            DiagnosticSeverity::Ok => "[ok]",
            DiagnosticSeverity::Info => "[info]",
            DiagnosticSeverity::Warn => "[warn]",
            DiagnosticSeverity::Error => "[err]",
        };
        println!("  {tag} {}: {}", check.name, check.detail);
        if let Some(ref remediation) = check.remediation {
            println!("    remediation: {remediation}");
        }
    }

    println!("  discovered ports: {}", report.discovered_ports.len());

    if let Some(ref path) = args.export_bundle {
        let bundle_path = export_diagnostic_bundle(path, &[])?;
        println!("  diagnostic bundle exported to: {}", bundle_path.display());
    }

    Ok(ExitCode::SUCCESS)
}

/// Handle the `export-config` subcommand.
fn command_export_config(args: ExportConfigArgs) -> Result<ExitCode, BrokerError> {
    let framing = parse_framing(&args.framing)?;
    let cfg = build_port_config(&args.port, args.baud, framing)?;
    let json = render_export_config(&cfg)?;
    println!("{json}");
    Ok(ExitCode::SUCCESS)
}

/// Dispatch a parsed CLI invocation.
async fn dispatch(cli: Cli) -> Result<ExitCode, BrokerError> {
    match cli.command {
        Command::Up(args) => command_up(args).await,
        Command::ListPorts => command_list_ports(),
        Command::Doctor(args) => command_doctor(args),
        Command::ExportConfig(args) => command_export_config(args),
    }
}

/// Report a `BrokerError` using its stable machine readable error code.
fn report_error(err: &BrokerError) {
    eprintln!("error[{:?}]: {err}", err.code());
}

#[tokio::main]
async fn main() -> ExitCode {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .try_init();

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return if err.exit_code() == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
        }
    };

    match dispatch(cli).await {
        Ok(code) => code,
        Err(err) => {
            report_error(&err);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use broker_core::ErrorCode;

    #[test]
    fn parses_up_with_mock_flag() {
        let cli = Cli::try_parse_from(["serialbroker", "up", "--mock"]).expect("parse up --mock");
        match cli.command {
            Command::Up(args) => {
                assert!(args.mock);
                assert_eq!(args.port, "/dev/ttyUSB0");
                assert_eq!(args.baud, 115_200);
            }
            other => panic!("unexpected subcommand: {other:?}"),
        }
    }

    #[test]
    fn parses_up_with_custom_port_and_baud() {
        let cli = Cli::try_parse_from([
            "serialbroker",
            "up",
            "--port",
            "/dev/ttyACM0",
            "--baud",
            "9600",
        ])
        .expect("parse up with overrides");
        match cli.command {
            Command::Up(args) => {
                assert_eq!(args.port, "/dev/ttyACM0");
                assert_eq!(args.baud, 9600);
                assert!(!args.mock);
            }
            other => panic!("unexpected subcommand: {other:?}"),
        }
    }

    #[test]
    fn parses_list_ports_and_doctor() {
        let cli = Cli::try_parse_from(["serialbroker", "list-ports"]).expect("parse list-ports");
        assert!(matches!(cli.command, Command::ListPorts));

        let cli = Cli::try_parse_from(["serialbroker", "doctor"]).expect("parse doctor");
        match cli.command {
            Command::Doctor(args) => {
                assert!(args.export_bundle.is_none());
            }
            other => panic!("unexpected subcommand: {other:?}"),
        }
    }

    #[test]
    fn parses_doctor_with_export_bundle() {
        let cli = Cli::try_parse_from([
            "serialbroker",
            "doctor",
            "--export-bundle",
            "/tmp/test-bundle.json",
        ])
        .expect("parse doctor --export-bundle");
        match cli.command {
            Command::Doctor(args) => {
                assert_eq!(
                    args.export_bundle,
                    Some(std::path::PathBuf::from("/tmp/test-bundle.json"))
                );
            }
            other => panic!("unexpected subcommand: {other:?}"),
        }
    }

    #[test]
    fn parses_export_config_with_framing() {
        let cli = Cli::try_parse_from([
            "serialbroker",
            "export-config",
            "--port",
            "/dev/ttyUSB1",
            "--baud",
            "19200",
            "--framing",
            "length-prefix",
        ])
        .expect("parse export-config");

        match cli.command {
            Command::ExportConfig(args) => {
                assert_eq!(args.port, "/dev/ttyUSB1");
                assert_eq!(args.baud, 19200);
                assert_eq!(args.framing, "length-prefix");
            }
            other => panic!("unexpected subcommand: {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_subcommand() {
        assert!(Cli::try_parse_from(["serialbroker", "nope"]).is_err());
    }

    #[test]
    fn parse_framing_covers_all_supported_modes() {
        assert_eq!(parse_framing("raw").expect("raw"), FramingMode::Raw);
        assert_eq!(
            parse_framing("LINE").expect("line"),
            FramingMode::Line { delimiter: b'\n' }
        );
        assert_eq!(parse_framing("cobs").expect("cobs"), FramingMode::Cobs);
        assert_eq!(
            parse_framing("length-prefix").expect("length-prefix"),
            FramingMode::LengthPrefix { header_bytes: 2 }
        );
    }

    #[test]
    fn parse_framing_rejects_unknown_mode() {
        let err = parse_framing("slip").expect_err("slip must be rejected");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn build_port_config_applies_defaults_and_validates() {
        let cfg =
            build_port_config("/dev/ttyUSB0", 115_200, FramingMode::Raw).expect("valid config");
        assert_eq!(cfg.port_name, "/dev/ttyUSB0");
        assert_eq!(cfg.baud_rate, 115_200);
        assert_eq!(cfg.framing, FramingMode::Raw);
        assert_eq!(cfg.data_bits, broker_core::protocol::DataBits::Eight);
        assert_eq!(cfg.parity, broker_core::protocol::Parity::None);
        assert_eq!(cfg.stop_bits, broker_core::protocol::StopBits::One);
        assert_eq!(cfg.flow_control, broker_core::protocol::FlowControl::None);
    }

    #[test]
    fn build_port_config_rejects_zero_baud() {
        let err = build_port_config("/dev/ttyUSB0", 0, FramingMode::Raw).expect_err("zero baud");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn build_port_config_rejects_empty_port() {
        let err = build_port_config("", 115_200, FramingMode::Raw).expect_err("empty port");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);

        let blank = build_port_config("   ", 115_200, FramingMode::Raw).expect_err("blank port");
        assert_eq!(blank.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn build_port_config_rejects_invalid_length_prefix_header() {
        let err = build_port_config(
            "/dev/ttyUSB0",
            115_200,
            FramingMode::LengthPrefix { header_bytes: 3 },
        )
        .expect_err("bad header width");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn render_export_config_produces_roundtrippable_json() {
        let cfg =
            build_port_config("/dev/ttyUSB2", 230_400, FramingMode::Cobs).expect("valid config");
        let json = render_export_config(&cfg).expect("render json");

        assert!(json.contains("\"port_name\": \"/dev/ttyUSB2\""));
        assert!(json.contains("\"baud_rate\": 230400"));

        let decoded: PortConfig = serde_json::from_str(&json).expect("decode json");
        assert_eq!(decoded, cfg);
    }

    #[test]
    fn render_export_config_preserves_line_framing_delimiter() {
        let cfg = build_port_config("/dev/ttyUSB0", 9600, FramingMode::Line { delimiter: b'\r' })
            .expect("valid config");
        let json = render_export_config(&cfg).expect("render json");
        let decoded: PortConfig = serde_json::from_str(&json).expect("decode json");
        assert_eq!(decoded.framing, FramingMode::Line { delimiter: b'\r' });
    }

    #[test]
    fn render_export_config_rejects_invalid_config() {
        let cfg = PortConfig {
            baud_rate: 0,
            ..PortConfig::default()
        };
        let err = render_export_config(&cfg).expect_err("zero baud must not render");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[tokio::test]
    async fn mock_smoke_transfers_ping_payload_without_hardware() {
        let transferred = run_mock_smoke("mock0", 115_200)
            .await
            .expect("mock smoke session");
        assert_eq!(transferred, MOCK_PING_PAYLOAD.len() * 2);
    }

    #[tokio::test]
    async fn mock_smoke_rejects_invalid_port() {
        let err = run_mock_smoke("", 115_200).await.expect_err("empty port");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);

        let err = run_mock_smoke("mock0", 0).await.expect_err("zero baud");
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[tokio::test]
    async fn doctor_exports_valid_bundle_file() {
        let temp_path = std::env::temp_dir().join(format!(
            "broker-cli-test-bundle-{}-{}.json",
            std::process::id(),
            LOCK_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));

        let args = DoctorArgs {
            export_bundle: Some(temp_path.clone()),
        };

        let result = command_doctor(args);
        assert!(result.is_ok(), "command_doctor should succeed: {result:?}");

        let content =
            std::fs::read_to_string(&temp_path).expect("bundle file should exist and be readable");

        let parsed: serde_json::Value =
            serde_json::from_str(&content).expect("bundle should be valid JSON");

        assert_eq!(
            parsed
                .get("report")
                .and_then(|r| r.get("contract_version"))
                .and_then(|v| v.as_str()),
            Some(CONTRACT_VERSION),
            "bundle report must contain contract_version"
        );

        let _ = std::fs::remove_file(&temp_path);
    }
}
