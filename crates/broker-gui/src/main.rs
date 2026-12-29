//! SerialBroker GUI application entry point.

mod app;
mod commands;
mod config;
mod fonts;
mod session;
mod stats;
mod terminal;
mod toast;
mod ui;

use app::SerialBrokerApp;
use clap::Parser;
use eframe::egui;

/// Command-line arguments for SerialBroker GUI.
#[derive(Parser, Debug)]
#[command(
    name = "serialbroker-gui",
    version,
    about = "SerialBroker desktop GUI application"
)]
struct Cli {
    /// Enable mock mode for testing without hardware.
    #[arg(long)]
    mock: bool,

    /// Target frames per second (30-60).
    #[arg(long, default_value = "60")]
    fps: u32,

    /// Auto-connect to a saved session by name on startup.
    #[arg(long)]
    session: Option<String>,
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("serialbroker")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "SerialBroker",
        native_options,
        Box::new(move |cc| {
            fonts::configure_fonts(&cc.egui_ctx);
            let app = SerialBrokerApp::new_live(cli.fps, cli.mock, cli.session)?;
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{clamp_fps, frame_interval, MAX_FPS, MIN_FPS};
    use crate::config::SavedVirtualPort;
    use crate::session::{
        format_payload, DisplayFormat, GuiLogEntry, VirtualPortRuntime, MAX_GUI_LOG_ENTRIES,
    };
    use broker_core::{ConnectionState, VirtualPortKind, VirtualPortSpec};
    use bytes::Bytes;
    use std::time::Duration;

    #[test]
    fn test_clamp_fps_bounds() {
        assert_eq!(clamp_fps(1), MIN_FPS);
        assert_eq!(clamp_fps(30), 30);
        assert_eq!(clamp_fps(60), 60);
        assert_eq!(clamp_fps(144), MAX_FPS);
    }

    #[test]
    fn test_frame_interval_bounds() {
        let i30 = frame_interval(30);
        let i60 = frame_interval(60);
        assert!(i30 > i60);
        assert!(i60 >= Duration::from_millis(16));
    }

    #[test]
    fn test_format_payload_variants() {
        let data = b"Hi\x00!";
        assert_eq!(format_payload(data, DisplayFormat::Raw), "Hi\0!");
        assert_eq!(format_payload(data, DisplayFormat::Hex), "48 69 00 21");
        assert_eq!(format_payload(data, DisplayFormat::Ascii), "Hi.!");
    }

    #[test]
    fn test_push_log_enforces_max_entries() {
        let mut app = SerialBrokerApp::new_headless(60);
        for i in 0..(MAX_GUI_LOG_ENTRIES + 50) {
            app.session.push_log(GuiLogEntry {
                seq: i as u64,
                text: format!("entry-{i}"),
                payload: None,
            });
        }
        assert_eq!(app.session.logs.len(), MAX_GUI_LOG_ENTRIES);
        assert_eq!(app.session.logs.front().unwrap().seq, 50);
    }

    #[test]
    fn test_filtered_logs_substring_filtering() {
        let mut app = SerialBrokerApp::new_headless(60);
        app.session.push_log(GuiLogEntry {
            seq: 1,
            text: "ALPHA".to_string(),
            payload: Some(Bytes::from_static(b"ok")),
        });
        app.session.push_log(GuiLogEntry {
            seq: 2,
            text: "BETA".to_string(),
            payload: None,
        });
        app.filter_text = "alpha".to_string();
        let filtered = app.filtered_logs();
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].contains("ALPHA"));
    }

    #[test]
    fn test_saved_vport_survives_disconnect_and_suspends() {
        let mut app = SerialBrokerApp::new_live(60, true, None).unwrap();
        // Isolate test from the user's real ~/.config/serialbroker/gui.json
        app.config_path = None;
        app.config = crate::config::AppConfig::default();
        app.config.ui.mock_mode = true;
        app.active_session_idx = None;
        app.connect().unwrap();
        assert_eq!(app.session.connection_state, ConnectionState::Connected);

        let spec = VirtualPortSpec {
            id: "maoK3".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 0 },
            read_only: false,
        };
        let ep = app.add_live_virtual_port(spec, None).unwrap();
        assert!(ep.starts_with("127.0.0.1:"));
        assert_eq!(app.current_profile().virtual_ports.len(), 1);
        assert!(matches!(
            app.session.vport_state("maoK3"),
            VirtualPortRuntime::Active { .. }
        ));

        // Disconnect must preserve the saved virtual port and transition runtime to Suspended
        app.disconnect();
        assert_eq!(app.session.connection_state, ConnectionState::Disconnected);
        assert_eq!(app.current_profile().virtual_ports.len(), 1);
        assert_eq!(
            app.session.vport_state("maoK3"),
            VirtualPortRuntime::Suspended
        );
    }

    #[test]
    fn test_upsert_and_delete_saved_vport_validation() {
        let mut app = SerialBrokerApp::new_headless(60);
        let empty = SavedVirtualPort {
            id: "  ".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 2999 },
            read_only: false,
            auto_activate: true,
            was_active: false,
            remember_token: false,
            token: None,
        };
        assert!(app.upsert_saved_vport(empty, None).is_err());

        let valid = SavedVirtualPort {
            id: "vp1".to_string(),
            kind: VirtualPortKind::TcpLoopback { port: 2999 },
            read_only: false,
            auto_activate: true,
            was_active: false,
            remember_token: false,
            token: None,
        };
        assert!(app.upsert_saved_vport(valid.clone(), None).is_ok());
        assert!(app.upsert_saved_vport(valid, None).is_err());
        assert!(app.delete_saved_vport("vp1"));
        assert!(!app.delete_saved_vport("vp1"));
    }

    #[test]
    fn test_headless_egui_render_smoke() {
        let mut app = SerialBrokerApp::new_headless(60);
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.render_ui(ctx);
        });
    }

    #[test]
    fn test_terminal_search_ctrl_f_and_navigation() {
        let mut app = SerialBrokerApp::new_headless(60);
        app.session
            .terminal
            .push_bytes(b"line1 foo\r\nline2 bar\r\nline3 FOO\r\n");

        // Pre-fill from single-line terminal selection
        app.session
            .terminal
            .select_word_at(crate::terminal::TermPos { row: 0, col: 6 });
        assert_eq!(app.session.terminal.selected_text().as_deref(), Some("foo"));

        // Press Ctrl+F via headless egui RawInput
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            modifiers: egui::Modifiers::CTRL,
            events: vec![egui::Event::Key {
                key: egui::Key::F,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.render_ui(ctx);
        });

        assert!(app.terminal_search.open);
        assert_eq!(app.terminal_search.query, "foo");
        assert_eq!(app.terminal_search.matches.len(), 2);
        assert_eq!(app.terminal_search.current_match, Some(0));
        assert!(!app.auto_scroll);

        // Next and Prev wrap around cleanly
        app.terminal_search_next();
        assert_eq!(app.terminal_search.current_match, Some(1));
        app.terminal_search_next();
        assert_eq!(app.terminal_search.current_match, Some(0));
        app.terminal_search_prev();
        assert_eq!(app.terminal_search.current_match, Some(1));

        // Case-sensitive toggle narrows matches
        app.terminal_search.case_sensitive = true;
        app.sync_terminal_search(true);
        assert_eq!(app.terminal_search.matches.len(), 1);
        assert_eq!(app.terminal_search.current_match, Some(0));

        // Close restores focus request to terminal
        app.close_terminal_search();
        assert!(!app.terminal_search.open);
        assert!(app.focus_terminal_next_frame);
    }

    #[test]
    fn test_terminal_visual_rows_and_packet_log_caches_are_zero_copy_when_unchanged() {
        let mut app = SerialBrokerApp::new_headless(60);
        app.session
            .terminal
            .push_bytes(b"hello world\r\nsecond line");

        let rows1 = app.session.terminal.visual_rows_cached(80, true, true);
        let rows2 = app.session.terminal.visual_rows_cached(80, true, true);
        assert!(
            std::sync::Arc::ptr_eq(&rows1, &rows2),
            "unchanged visual_rows_cached must reuse the same Arc without reallocating"
        );
        assert_eq!(app.session.terminal.max_row_len_cached(), 11);

        app.session.terminal.push_bytes(b"\r\n01234567890123456789");
        let rows3 = app.session.terminal.visual_rows_cached(80, true, true);
        assert!(!std::sync::Arc::ptr_eq(&rows1, &rows3));
        assert_eq!(app.session.terminal.max_row_len_cached(), 20);

        app.session.push_log(GuiLogEntry {
            seq: 1,
            text: "RX".to_string(),
            payload: Some(Bytes::from_static(b"\xAB\xCD")),
        });
        app.display_format = DisplayFormat::Hex;
        assert_eq!(app.filtered_logs_cached(), &["RX: AB CD".to_string()]);
        app.session.clear_logs();
        assert!(app.filtered_logs_cached().is_empty());
    }
}
