//! SerialBroker TUI frontend (Worker App & QA Stream #2).

use std::collections::VecDeque;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use broker_core::{
    BrokerEngine, BrokerError, BrokerEvent, BrokerStats, ConnectionState, FramingMode,
    MockSerialConfig, MockSerialDriver, PortConfig, ReconnectPolicy, SessionGuard,
    TokioSerialTransport, CONTRACT_VERSION,
};

use clap::Parser;
use ratatui::{
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph},
    Frame,
};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(
    name = "serialbroker-tui",
    version,
    about = "SerialBroker terminal UI dashboard"
)]
struct Cli {
    /// Serial port device path
    #[arg(long, default_value = "/dev/ttyUSB0")]
    port: String,

    /// Baud rate
    #[arg(long, default_value = "115200")]
    baud: u32,

    /// Use mock serial driver instead of real hardware
    #[arg(long, default_value = "false")]
    mock: bool,
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

pub const MAX_LOG_LINES: usize = 500;
const MAX_TUI_EVENTS_PER_TICK: usize = 256;

// ---------------------------------------------------------------------------
// TuiState
// ---------------------------------------------------------------------------

pub struct TuiState {
    pub port_name: String,
    pub baud_rate: u32,
    pub framing: FramingMode,
    pub connection: ConnectionState,
    pub stats: BrokerStats,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub logs: VecDeque<String>,
}

impl TuiState {
    pub fn new(port_name: String, baud_rate: u32, framing: FramingMode) -> Self {
        Self {
            port_name,
            baud_rate,
            framing,
            connection: ConnectionState::Disconnected,
            stats: BrokerStats::default(),
            rx_bps: 0.0,
            tx_bps: 0.0,
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
        }
    }

    /// Push a log line, enforcing the strict `MAX_LOG_LINES` bound via DropOldest.
    pub fn push_log(&mut self, line: String) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    /// Apply a `BrokerEvent` to update connection state, stats, and logs.
    pub fn apply_event(&mut self, event: &BrokerEvent) {
        match event {
            BrokerEvent::StateChanged(state) => {
                self.push_log(format!("State changed: {:?}", state));
                self.connection = *state;
            }
            BrokerEvent::RxData { seq, payload, .. } => {
                self.push_log(format!("RX seq={} len={}", seq, payload.len()));
            }
            BrokerEvent::TxData {
                client_id, payload, ..
            } => {
                let text = String::from_utf8_lossy(payload);
                self.push_log(format!(
                    "TX client={} len={} data={}",
                    client_id,
                    payload.len(),
                    text.trim_end()
                ));
            }
            BrokerEvent::TxAck {
                client_id,
                bytes_written,
            } => {
                self.push_log(format!(
                    "TX ack client={} bytes={}",
                    client_id, bytes_written
                ));
            }
            BrokerEvent::ControlAck {
                client_id,
                baud_rate,
                dtr,
                rts,
                ok,
                ..
            } => {
                self.push_log(format!(
                    "CTRL client={} baud={} dtr={:?} rts={:?} ok={}",
                    client_id, baud_rate, dtr, rts, ok
                ));
            }
            BrokerEvent::VirtualPortAdded { id } => {
                self.push_log(format!("Virtual port added: {}", id));
            }
            BrokerEvent::VirtualPortRemoved { id } => {
                self.push_log(format!("Virtual port removed: {}", id));
            }
            BrokerEvent::BackpressureDropped {
                client_id,
                dropped_count,
                policy,
            } => {
                self.push_log(format!(
                    "Backpressure drop client={:?} count={} policy={:?}",
                    client_id, dropped_count, policy
                ));
            }
            BrokerEvent::StatusSnapshot { state, stats } => {
                self.connection = *state;
                self.stats = stats.clone();
                self.push_log(format!(
                    "Status: state={:?} rx={} tx={}",
                    state, stats.rx_bytes, stats.tx_bytes
                ));
            }
            BrokerEvent::Error { code, message } => {
                self.push_log(format!("Error [{:?}]: {}", code, message));
            }
        }
    }

    /// Update throughput rates (bits/sec) based on byte counters and elapsed time.
    pub fn update_rates(&mut self, prev_rx: u64, prev_tx: u64, elapsed_secs: f64) {
        if elapsed_secs > 0.0 {
            let delta_rx = self.stats.rx_bytes.saturating_sub(prev_rx) as f64;
            let delta_tx = self.stats.tx_bytes.saturating_sub(prev_tx) as f64;
            self.rx_bps = (delta_rx * 8.0) / elapsed_secs;
            self.tx_bps = (delta_tx * 8.0) / elapsed_secs;
        }
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

fn format_rate(bps: f64) -> String {
    if bps >= 1_000_000.0 {
        format!("{:.2} Mbps", bps / 1_000_000.0)
    } else if bps >= 1_000.0 {
        format!("{:.2} Kbps", bps / 1_000.0)
    } else {
        format!("{:.2} bps", bps)
    }
}

fn format_framing(f: &FramingMode) -> String {
    match f {
        FramingMode::Raw => "Raw".to_string(),
        FramingMode::Line { delimiter } => format!("Line(0x{:02X})", delimiter),
        FramingMode::Cobs => "COBS".to_string(),
        FramingMode::LengthPrefix { header_bytes } => {
            format!("LengthPrefix({}B)", header_bytes)
        }
    }
}

// ---------------------------------------------------------------------------
// draw_ui
// ---------------------------------------------------------------------------

pub fn draw_ui(frame: &mut Frame<'_>, state: &TuiState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(7), // Port Status
            Constraint::Length(7), // Active Readers & Backpressure
            Constraint::Length(7), // Throughput
            Constraint::Min(10),   // Live Log
        ])
        .split(frame.area());

    // Panel 1: Port Status
    let port_status = {
        let text = vec![
            Line::from(vec![
                Span::styled("Port: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(&state.port_name),
            ]),
            Line::from(vec![
                Span::styled("Baud: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(state.baud_rate.to_string()),
            ]),
            Line::from(vec![
                Span::styled(
                    "Connection: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("{:?}", state.connection)),
            ]),
            Line::from(vec![
                Span::styled("Framing: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(format_framing(&state.framing)),
            ]),
            Line::from(vec![
                Span::styled("Contract: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(CONTRACT_VERSION),
            ]),
        ];
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Port Status")
                .border_style(Style::default().fg(Color::Cyan)),
        )
    };
    frame.render_widget(port_status, chunks[0]);

    // Panel 2: Active Readers & Backpressure
    let readers = {
        let text = vec![
            Line::from(vec![
                Span::styled(
                    "Active Readers: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(state.stats.active_readers.to_string()),
            ]),
            Line::from(vec![
                Span::styled(
                    "Dropped RX Events: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(state.stats.dropped_rx_events.to_string()),
            ]),
            Line::from(vec![
                Span::styled(
                    "Dropped TX Requests: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(state.stats.dropped_tx_requests.to_string()),
            ]),
            Line::from(vec![
                Span::styled(
                    "Reconnect Count: ",
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(state.stats.reconnect_count.to_string()),
            ]),
        ];
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Active Readers & Backpressure")
                .border_style(Style::default().fg(Color::Yellow)),
        )
    };
    frame.render_widget(readers, chunks[1]);

    // Panel 3: Throughput
    let throughput = {
        let text = vec![
            Line::from(vec![
                Span::styled("RX Bytes: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(state.stats.rx_bytes.to_string()),
            ]),
            Line::from(vec![
                Span::styled("TX Bytes: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(state.stats.tx_bytes.to_string()),
            ]),
            Line::from(vec![
                Span::styled("RX Rate: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(format_rate(state.rx_bps)),
            ]),
            Line::from(vec![
                Span::styled("TX Rate: ", Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(format_rate(state.tx_bps)),
            ]),
        ];
        Paragraph::new(text).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Throughput")
                .border_style(Style::default().fg(Color::Green)),
        )
    };
    frame.render_widget(throughput, chunks[2]);

    // Panel 4: Live Log
    let live_log = {
        let items: Vec<ListItem> = state
            .logs
            .iter()
            .rev()
            .take(100)
            .map(|line| ListItem::new(Line::from(line.as_str())))
            .collect();
        List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Live Log")
                .border_style(Style::default().fg(Color::Magenta))
                .title_bottom(Line::from("Press 'q' or Ctrl+C to quit")),
        )
    };
    frame.render_widget(live_log, chunks[3]);
}

// ---------------------------------------------------------------------------
// TerminalGuard (RAII)
// ---------------------------------------------------------------------------

struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // Best-effort restore terminal state; ignore errors during teardown.
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen);
    }
}

// ---------------------------------------------------------------------------
// Async main
// ---------------------------------------------------------------------------

async fn run_tui(cli: Cli) -> Result<(), BrokerError> {
    let port_config = PortConfig {
        port_name: cli.port.clone(),
        baud_rate: cli.baud,
        ..PortConfig::default()
    };
    port_config.validate()?;

    let _session_guard = if cli.mock {
        let lock_path =
            std::env::temp_dir().join(format!("broker-tui-mock-{}.lock", std::process::id()));
        SessionGuard::acquire_at(lock_path, &cli.port)?
    } else {
        SessionGuard::acquire(&cli.port)?
    };

    // Spawn broker engine before taking over the terminal so errors print cleanly.
    let (handle, join_handle, _mock_handle) = if cli.mock {
        let mock_cfg = MockSerialConfig {
            port_name: cli.port.clone(),
            baud_rate: cli.baud,
            loopback: true,
            ..MockSerialConfig::default()
        };
        let (driver, mock_handle) = MockSerialDriver::pair(mock_cfg)?;
        let (h, jh) = BrokerEngine::spawn(port_config.clone(), driver, ReconnectPolicy::default())?;
        (h, jh, Some(mock_handle))
    } else {
        let transport = TokioSerialTransport::open(port_config.clone())?;
        let (h, jh) =
            BrokerEngine::spawn(port_config.clone(), transport, ReconnectPolicy::default())?;
        (h, jh, None)
    };

    let mut subscriber = handle.subscribe();

    crossterm::terminal::enable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    let _terminal_guard = TerminalGuard;

    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(std::io::stdout()))?;

    let mut state = TuiState::new(cli.port.clone(), cli.baud, FramingMode::Raw);

    // Dedicated OS thread for blocking crossterm event polling so we never block Tokio workers.
    let input_stop = Arc::new(AtomicBool::new(false));
    let input_stop_thread = Arc::clone(&input_stop);
    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(32);
    let input_thread = std::thread::spawn(move || {
        while !input_stop_thread.load(Ordering::Relaxed) {
            if crossterm::event::poll(Duration::from_millis(50)).unwrap_or(false) {
                if let Ok(crossterm::event::Event::Key(key)) = crossterm::event::read() {
                    if key_tx.blocking_send(key).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut prev_rx: u64 = 0;
    let mut prev_tx: u64 = 0;
    let mut last_rate_sample = Instant::now();
    let rate_interval = Duration::from_millis(250);
    let mut render_interval = tokio::time::interval(Duration::from_millis(50));
    render_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut should_quit = false;
    while !should_quit {
        // Drain bounded number of broker events per tick to guarantee UI responsiveness at 3+ Mbps.
        for _ in 0..MAX_TUI_EVENTS_PER_TICK {
            match subscriber.try_recv() {
                Some(event) => state.apply_event(&event),
                None => break,
            }
        }

        // Lock-free stats snapshot & accurate elapsed-time rate calculation.
        state.stats = handle.stats_snapshot();
        let elapsed = last_rate_sample.elapsed();
        if elapsed >= rate_interval {
            state.update_rates(prev_rx, prev_tx, elapsed.as_secs_f64());
            prev_rx = state.stats.rx_bytes;
            prev_tx = state.stats.tx_bytes;
            last_rate_sample = Instant::now();
        }

        let _ = terminal.draw(|f| draw_ui(f, &state));

        tokio::select! {
            _ = render_interval.tick() => {}
            maybe_key = key_rx.recv() => {
                match maybe_key {
                    Some(key) => {
                        let is_ctrl_c = key.code == crossterm::event::KeyCode::Char('c')
                            && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL);
                        if key.code == crossterm::event::KeyCode::Char('q')
                            || key.code == crossterm::event::KeyCode::Esc
                            || is_ctrl_c
                        {
                            should_quit = true;
                        }
                    }
                    None => {
                        should_quit = true;
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                should_quit = true;
            }
        }
    }

    input_stop.store(true, Ordering::Relaxed);
    drop(key_rx);
    let _ = input_thread.join();

    let _ = tokio::time::timeout(Duration::from_secs(2), handle.shutdown()).await;
    let abort_handle = join_handle.abort_handle();
    if tokio::time::timeout(Duration::from_secs(2), join_handle)
        .await
        .is_err()
    {
        abort_handle.abort();
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_tui(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error[{:?}]: {err}", err.code());
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use broker_core::protocol::{DropPolicy, ErrorCode};
    use ratatui::backend::TestBackend;

    #[test]
    fn push_log_enforces_max_lines() {
        let mut state = TuiState::new("/dev/test".to_string(), 9600, FramingMode::Raw);

        // Push more than MAX_LOG_LINES
        for i in 0..(MAX_LOG_LINES + 100) {
            state.push_log(format!("Log line {}", i));
        }

        // Should be strictly bounded to MAX_LOG_LINES
        assert_eq!(state.logs.len(), MAX_LOG_LINES);

        // Oldest lines should have been dropped (DropOldest policy)
        // First line should be MAX_LOG_LINES + 100 - MAX_LOG_LINES = 100
        assert_eq!(state.logs.front().unwrap(), "Log line 100");
        // Last line should be the most recent
        assert_eq!(
            state.logs.back().unwrap(),
            &format!("Log line {}", MAX_LOG_LINES + 99)
        );
    }

    #[test]
    fn apply_event_updates_state() {
        let mut state = TuiState::new("/dev/test".to_string(), 115200, FramingMode::Raw);

        // Test StateChanged event
        let event = BrokerEvent::StateChanged(ConnectionState::Connected);
        state.apply_event(&event);
        assert_eq!(state.connection, ConnectionState::Connected);
        assert_eq!(state.logs.len(), 1);
        assert!(state.logs[0].contains("Connected"));

        // Test StatusSnapshot event
        let stats = BrokerStats {
            rx_bytes: 1024,
            tx_bytes: 512,
            dropped_rx_events: 2,
            dropped_tx_requests: 1,
            active_readers: 3,
            reconnect_count: 0,
        };
        let event = BrokerEvent::StatusSnapshot {
            state: ConnectionState::Connected,
            stats: stats.clone(),
        };
        state.apply_event(&event);
        assert_eq!(state.stats, stats);
        assert_eq!(state.logs.len(), 2);

        // Test Error event
        let event = BrokerEvent::Error {
            code: ErrorCode::Io,
            message: "test error".to_string(),
        };
        state.apply_event(&event);
        assert_eq!(state.logs.len(), 3);
        assert!(state.logs[2].contains("test error"));

        // Test BackpressureDropped event
        let event = BrokerEvent::BackpressureDropped {
            client_id: Some(42),
            dropped_count: 5,
            policy: DropPolicy::DropOldest,
        };
        state.apply_event(&event);
        assert_eq!(state.logs.len(), 4);
        assert!(state.logs[3].contains("Backpressure"));
    }

    #[test]
    fn draw_ui_renders_all_panels() {
        let backend = TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();

        let mut state = TuiState::new("/dev/ttyUSB0".to_string(), 115200, FramingMode::Raw);
        state.connection = ConnectionState::Connected;
        state.stats = BrokerStats {
            rx_bytes: 2048,
            tx_bytes: 1024,
            dropped_rx_events: 1,
            dropped_tx_requests: 0,
            active_readers: 2,
            reconnect_count: 0,
        };
        state.push_log("Test log entry".to_string());

        terminal.draw(|f| draw_ui(f, &state)).unwrap();

        // Verify all 4 panel titles are rendered
        let buffer = terminal.backend().buffer().clone();
        let content: String = buffer.content().iter().map(|cell| cell.symbol()).collect();

        assert!(content.contains("Port Status"), "Missing Port Status panel");
        assert!(
            content.contains("Active Readers"),
            "Missing Active Readers panel"
        );
        assert!(content.contains("Throughput"), "Missing Throughput panel");
        assert!(content.contains("Live Log"), "Missing Live Log panel");

        // Verify some state values are rendered
        assert!(content.contains("/dev/ttyUSB0"), "Missing port name");
        assert!(content.contains("115200"), "Missing baud rate");
        assert!(content.contains("2048"), "Missing rx_bytes");
        assert!(content.contains("1024"), "Missing tx_bytes");
        assert!(content.contains("Test log entry"), "Missing log entry");
    }
}
