//! `broker-cli`: the operator-facing worker app and QA harness for SerialBroker.
//!
//! This binary is a thin, testable shell around the frozen v1.0 contract exposed by
//! `broker-core`. All validation and serialization logic lives in small helper
//! functions so that it can be exercised by unit tests without spawning a process.

use std::process::ExitCode;

use broker_core::protocol::{BrokerError, FramingMode, PortConfig, CONTRACT_VERSION};
use broker_core::transport::{MockSerialConfig, MockSerialDriver, SerialTransport};
use clap::{Args, Parser, Subcommand};

/// Payload exchanged during the zero-hardware mock loopback smoke session.
const MOCK_PING_PAYLOAD: &[u8] = b"SERIALBROKER_PING\n";

/// SerialBroker command line interface.
#[derive(Debug, Parser)]
#[command(
    name = "serialbroker",
    version,
    about = "SerialBroker worker app & QA stream (Stream #2)",
    long_about = "Operator CLI for the SerialBroker serial bridge. Talks exclusively through the frozen v1.0 broker-core contract."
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
    Doctor,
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
/// The session writes [`MOCK_PING_PAYLOAD`] into a `MockSerialDriver` pair with loopback
/// enabled, reads it back through the `SerialTransport` trait, verifies an exact payload
/// match, and closes the transport cleanly.
pub async fn run_mock_smoke(port: &str, baud: u32) -> Result<usize, BrokerError> {
    let cfg = build_port_config(port, baud, FramingMode::Raw)?;

    let mock_cfg = MockSerialConfig {
        port_name: cfg.port_name.clone(),
        baud_rate: cfg.baud_rate,
        loopback: true,
        ..MockSerialConfig::default()
    };

    let (mut driver, _handle) = MockSerialDriver::pair(mock_cfg)?;

    let written = driver.write_all(MOCK_PING_PAYLOAD).await?;

    let mut buf = vec![0u8; MOCK_PING_PAYLOAD.len()];
    let read = driver.read_chunk(&mut buf).await?;

    if read != MOCK_PING_PAYLOAD.len() || buf.as_slice() != MOCK_PING_PAYLOAD {
        return Err(BrokerError::Transport(format!(
            "mock loopback payload mismatch: expected {} bytes, read {} bytes",
            MOCK_PING_PAYLOAD.len(),
            read
        )));
    }

    driver.flush().await?;
    driver.close().await?;

    Ok(written + read)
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

    println!("serialbroker up: contract v{CONTRACT_VERSION}");
    println!(
        "serialbroker up: port={} baud={}",
        cfg.port_name, cfg.baud_rate
    );
    println!(
        "serialbroker up: hardware attach lands in Phase 2; pass --mock for a zero-hardware smoke session"
    );
    Ok(ExitCode::SUCCESS)
}

/// Handle the `list-ports` subcommand.
fn command_list_ports() -> ExitCode {
    println!("serialbroker list-ports: contract v{CONTRACT_VERSION}");
    println!("  discovery backend : mock (Phase 1 stub)");
    println!("  mock ports        : mock0, mock1");
    println!("  host enumeration  : not implemented in Phase 1");
    ExitCode::SUCCESS
}

/// Handle the `doctor` subcommand.
fn command_doctor() -> ExitCode {
    println!("serialbroker doctor: contract v{CONTRACT_VERSION}");
    println!("  [ok]   contract version      : {CONTRACT_VERSION}");
    println!(
        "  [info]   platform              : {} / {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("  [stub]   device permissions    : dialout group check deferred to Phase 2");
    println!("  [stub]   kernel driver         : ftdi_sio / cp210x probe deferred to Phase 2");
    println!("  [stub]   udev rules            : not shipped in Phase 1");
    println!("  [ok]   mock transport        : MockSerialDriver loopback available");
    ExitCode::SUCCESS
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
        Command::ListPorts => Ok(command_list_ports()),
        Command::Doctor => Ok(command_doctor()),
        Command::ExportConfig(args) => command_export_config(args),
    }
}

/// Report a `BrokerError` using its stable machine readable error code.
fn report_error(err: &BrokerError) {
    eprintln!("error[{:?}]: {err}", err.code());
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let mut stderr = std::io::stderr();
            let _ = std::io::Write::write_all(&mut stderr, err.to_string().as_bytes());
            return ExitCode::FAILURE;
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
    use broker_core::protocol::ErrorCode;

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
        assert!(matches!(cli.command, Command::Doctor));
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
}
