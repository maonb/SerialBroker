//! Top menu bar, session tab bar, clickable status bar chips, and toast overlay.

use crate::app::{SerialBrokerApp, BAUD_PRESETS};
use crate::commands::GuiCommand;
use crate::config::{DockTab, LineEndingChoice, RailTab};
use crate::stats::{format_bytes, format_rate, format_uptime};
use crate::toast::ToastLevel;
use broker_core::ConnectionState;
use eframe::egui;

/// Render the 2-row top chrome: Menu bar + Session tab bar with Quick Connect & unified Connect button.
pub fn render_menu_and_tab_bar(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    egui::TopBottomPanel::top("top_chrome").show(ctx, |ui| {
        // Row 1: Menu bar + Command Palette trigger
        egui::menu::bar(ui, |ui| {
            ui.menu_button("Session", |ui| {
                if ui.button("New Session...  (Ctrl+Shift+N)").clicked() {
                    app.pending_command = Some(GuiCommand::NewSession);
                    ui.close_menu();
                }
                if ui
                    .button("Edit Current Session...  (Ctrl+Shift+E)")
                    .clicked()
                {
                    app.pending_command = Some(GuiCommand::EditCurrentSession);
                    ui.close_menu();
                }
                ui.separator();
                let conn_label = if app.session.is_connected() {
                    "Disconnect  (Ctrl+Shift+O)"
                } else {
                    "Connect  (Ctrl+Shift+O)"
                };
                if ui.button(conn_label).clicked() {
                    app.pending_command = Some(GuiCommand::ToggleConnect);
                    ui.close_menu();
                }
            });

            ui.menu_button("Edit", |ui| {
                if ui.button("Find in Terminal  (Ctrl+F)").clicked() {
                    app.pending_command = Some(GuiCommand::FindInTerminal);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Clear Terminal  (Ctrl+Shift+K)").clicked() {
                    app.pending_command = Some(GuiCommand::ClearTerminal);
                    ui.close_menu();
                }
            });

            ui.menu_button("View", |ui| {
                if ui
                    .checkbox(&mut app.config.ui.sidebar_open, "Sidebar  (Ctrl+B)")
                    .changed()
                {
                    app.mark_config_dirty();
                }
                if ui
                    .checkbox(&mut app.config.ui.dock_open, "Bottom Dock  (Ctrl+J)")
                    .changed()
                {
                    app.mark_config_dirty();
                }
                if ui.button("Focus Mode  (F11)").clicked() {
                    app.pending_command = Some(GuiCommand::ToggleFocusMode);
                    ui.close_menu();
                }
            });

            ui.menu_button("Terminal", |ui| {
                let mut echo = app.current_profile().local_echo;
                if ui.checkbox(&mut echo, "Local Echo").changed() {
                    app.current_profile_mut().local_echo = echo;
                }
                ui.checkbox(&mut app.auto_scroll, "Auto-scroll");
                if ui
                    .checkbox(&mut app.config.ui.terminal_wrap, "Line Wrap  (Alt+Z)")
                    .changed()
                {
                    app.mark_config_dirty();
                }
                if ui
                    .checkbox(
                        &mut app.config.ui.show_tx_in_terminal,
                        "Show TX Annotations in Terminal",
                    )
                    .changed()
                {
                    app.mark_config_dirty();
                }
                ui.separator();
                let connected = app.session.is_connected();
                let mut dtr = app.session.current_dtr.unwrap_or(false);
                if ui
                    .add_enabled(connected, egui::Checkbox::new(&mut dtr, "DTR Line"))
                    .changed()
                {
                    app.apply_control_lines(Some(dtr), None);
                }
                let mut rts = app.session.current_rts.unwrap_or(false);
                if ui
                    .add_enabled(connected, egui::Checkbox::new(&mut rts, "RTS Line"))
                    .changed()
                {
                    app.apply_control_lines(None, Some(rts));
                }
                if ui
                    .add_enabled(connected, egui::Button::new("Purge RX/TX Buffers"))
                    .clicked()
                {
                    app.purge_serial_buffers(true, true);
                    ui.close_menu();
                }
            });

            ui.menu_button("Tools", |ui| {
                if ui.button("Refresh Ports").clicked() {
                    app.pending_command = Some(GuiCommand::RefreshPorts);
                    ui.close_menu();
                }
                if ui.button("Fix Permissions (sudo)...").clicked() {
                    app.pending_command = Some(GuiCommand::FixPermissions);
                    ui.close_menu();
                }
                if ui.button("Export Diagnostics").clicked() {
                    app.pending_command = Some(GuiCommand::ExportDiagnostics);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Settings...  (Ctrl+,)").clicked() {
                    app.pending_command = Some(GuiCommand::OpenSettings);
                    ui.close_menu();
                }
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Search commands...  Ctrl+Shift+P")
                    .on_hover_text("Open Command Palette")
                    .clicked()
                {
                    app.pending_command = Some(GuiCommand::OpenCommandPalette);
                }
            });
        });

        ui.separator();

        // Row 2: Session Tab + Quick Connect Chip + Unified Connect/Disconnect button
        ui.horizontal(|ui| {
            let profile = app.current_profile().clone();
            let tag_color = egui::Color32::from_rgb(
                profile.color_tag[0],
                profile.color_tag[1],
                profile.color_tag[2],
            );
            let state_dot = match app.session.connection_state {
                ConnectionState::Connected => egui::Color32::from_rgb(63, 185, 80),
                ConnectionState::Connecting | ConnectionState::Reconnecting { .. } => {
                    egui::Color32::from_rgb(210, 153, 34)
                }
                ConnectionState::Disconnected => egui::Color32::GRAY,
            };

            // Active session tab pill
            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(28, 33, 40))
                .stroke(egui::Stroke::new(1.0_f32, tag_color))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(state_dot, "●");
                        ui.strong(&profile.name);
                    });
                });

            if ui
                .button("+")
                .on_hover_text("New Session (Ctrl+Shift+N)")
                .clicked()
            {
                app.pending_command = Some(GuiCommand::NewSession);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Unified Connect / Disconnect button
                let (btn_text, btn_fill) = match app.session.connection_state {
                    ConnectionState::Connected => {
                        ("Disconnect", egui::Color32::from_rgb(180, 48, 48))
                    }
                    ConnectionState::Connecting => {
                        ("Connecting...", egui::Color32::from_rgb(180, 130, 30))
                    }
                    ConnectionState::Reconnecting { attempt } => (
                        if attempt > 0 {
                            "Cancel Reconnect"
                        } else {
                            "Reconnecting"
                        },
                        egui::Color32::from_rgb(180, 110, 30),
                    ),
                    ConnectionState::Disconnected => {
                        ("Connect", egui::Color32::from_rgb(35, 134, 54))
                    }
                };
                if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(btn_text)
                                .color(egui::Color32::WHITE)
                                .strong(),
                        )
                        .fill(btn_fill),
                    )
                    .on_hover_text("Connect / Disconnect (Ctrl+Shift+O)")
                    .clicked()
                {
                    app.pending_command = Some(GuiCommand::ToggleConnect);
                }

                // Quick serial settings chip
                let effective_baud = app.session.live_baud_rate.unwrap_or(profile.baud_rate);
                let serial_chip = format!(
                    "{} · {} {}",
                    if profile.effective_port_path().is_empty() {
                        "(no port)"
                    } else {
                        profile.effective_port_path()
                    },
                    effective_baud,
                    profile.serial_short_label()
                );
                egui::ComboBox::from_id_salt("quick_baud_chip")
                    .selected_text(serial_chip)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Custom:");
                            let mut baud_val = app.current_profile().baud_rate;
                            let resp = ui.add(
                                egui::DragValue::new(&mut baud_val)
                                    .range(1..=u32::MAX)
                                    .speed(1000.0)
                                    .suffix(" bps"),
                            );
                            if resp.changed() {
                                app.current_profile_mut().baud_rate = baud_val;
                                app.mark_config_dirty();
                            }
                            if app.session.is_connected()
                                && (resp.lost_focus() || ui.small_button("Apply").clicked())
                            {
                                app.apply_baud_rate(baud_val);
                            }
                        });
                        ui.separator();
                        ui.label("Quick Baud Rate:");
                        for &baud in BAUD_PRESETS {
                            if ui
                                .selectable_label(effective_baud == baud, format!("{baud}"))
                                .clicked()
                            {
                                app.apply_baud_rate(baud);
                            }
                        }
                        if app.session.is_connected() {
                            ui.separator();
                            ui.label("Control Lines:");
                            ui.horizontal(|ui| {
                                let mut dtr = app.session.current_dtr.unwrap_or(false);
                                if ui.checkbox(&mut dtr, "DTR").changed() {
                                    app.apply_control_lines(Some(dtr), None);
                                }
                                let mut rts = app.session.current_rts.unwrap_or(false);
                                if ui.checkbox(&mut rts, "RTS").changed() {
                                    app.apply_control_lines(None, Some(rts));
                                }
                                if ui.small_button("Purge").clicked() {
                                    app.purge_serial_buffers(true, true);
                                }
                            });
                        }
                        ui.separator();
                        if ui.button("Edit Full Session Settings...").clicked() {
                            app.pending_command = Some(GuiCommand::EditCurrentSession);
                        }
                    });

                if app.config.ui.mock_mode {
                    ui.colored_label(egui::Color32::from_rgb(210, 153, 34), "[MOCK]");
                }
            });
        });
    });
}

/// Render the clickable bottom status bar with human-readable metrics.
pub fn render_status_bar(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
        ui.horizontal(|ui| {
            // Connection state + uptime chip
            let (state_text, state_color) = match app.session.connection_state {
                ConnectionState::Disconnected => {
                    ("○ Disconnected".to_string(), egui::Color32::GRAY)
                }
                ConnectionState::Connecting => (
                    "◌ Connecting".to_string(),
                    egui::Color32::from_rgb(210, 153, 34),
                ),
                ConnectionState::Connected => {
                    let up = app
                        .session
                        .connected_since
                        .map(|t| format_uptime(t.elapsed().as_secs()))
                        .unwrap_or_else(|| "00:00:00".to_string());
                    (
                        format!("● Connected {up}"),
                        egui::Color32::from_rgb(63, 185, 80),
                    )
                }
                ConnectionState::Reconnecting { attempt } => (
                    format!("◌ Reconnecting ({attempt})"),
                    egui::Color32::from_rgb(210, 153, 34),
                ),
            };
            if ui
                .selectable_label(false, egui::RichText::new(state_text).color(state_color))
                .on_hover_text("Click to Connect / Disconnect")
                .clicked()
            {
                app.pending_command = Some(GuiCommand::ToggleConnect);
            }

            ui.separator();

            // RX/TX bytes & EMA rate chip
            let rx_str = format!(
                "↓ {} ({})",
                format_bytes(app.session.stats.rx_bytes),
                format_rate(app.session.throughput.rx_bytes_per_sec())
            );
            let tx_str = format!("↑ {}", format_bytes(app.session.stats.tx_bytes));
            if ui
                .selectable_label(false, format!("{rx_str}  {tx_str}"))
                .on_hover_text("Click to open Packet Log")
                .clicked()
            {
                app.config.ui.active_dock = DockTab::PacketLog;
                app.config.ui.dock_open = true;
                app.mark_config_dirty();
            }

            ui.separator();

            // Dropped events chip
            let dropped = app.session.stats.dropped_rx_events;
            let drop_color = if dropped > 0 {
                egui::Color32::from_rgb(248, 81, 73)
            } else {
                egui::Color32::GRAY
            };
            if ui
                .selectable_label(
                    false,
                    egui::RichText::new(format!("Drop: {dropped}")).color(drop_color),
                )
                .on_hover_text("Click to open Events Log")
                .clicked()
            {
                app.config.ui.active_dock = DockTab::Events;
                app.config.ui.dock_open = true;
                app.toasts.mark_events_read();
                app.mark_config_dirty();
            }

            ui.separator();

            // Virtual ports chip
            let active_vp = app.session.active_vport_count();
            let total_vp = app.current_profile().virtual_ports.len();
            let readers = app.session.stats.active_readers;
            if ui
                .selectable_label(
                    false,
                    format!("Vports: {active_vp}/{total_vp} · Readers: {readers}"),
                )
                .on_hover_text("Click to manage Virtual Ports")
                .clicked()
            {
                app.config.ui.active_rail = RailTab::VirtualPorts;
                app.config.ui.sidebar_open = true;
                app.mark_config_dirty();
            }

            // Right-aligned Line Ending quick switcher
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let cur_le = app.current_profile().line_ending;
                let le_label = match cur_le {
                    LineEndingChoice::Cr => "CR (\\r)",
                    LineEndingChoice::Lf => "LF (\\n)",
                    LineEndingChoice::CrLf => "CRLF (\\r\\n)",
                };
                if ui
                    .selectable_label(false, le_label)
                    .on_hover_text("Click to cycle Line Ending")
                    .clicked()
                {
                    let next = match cur_le {
                        LineEndingChoice::Cr => LineEndingChoice::Lf,
                        LineEndingChoice::Lf => LineEndingChoice::CrLf,
                        LineEndingChoice::CrLf => LineEndingChoice::Cr,
                    };
                    app.current_profile_mut().line_ending = next;
                }
            });
        });
    });
}

/// Render non-blocking toast notifications in the bottom-right corner.
pub fn render_toasts(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    if app.toasts.active_toasts().is_empty() {
        return;
    }

    let mut to_dismiss = None;
    egui::Area::new(egui::Id::new("toast_overlay"))
        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -36.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                for toast in app.toasts.active_toasts() {
                    let (bg, border) = match toast.level {
                        ToastLevel::Info => (
                            egui::Color32::from_rgb(28, 33, 40),
                            egui::Color32::from_rgb(56, 139, 253),
                        ),
                        ToastLevel::Success => (
                            egui::Color32::from_rgb(20, 42, 28),
                            egui::Color32::from_rgb(63, 185, 80),
                        ),
                        ToastLevel::Warning => (
                            egui::Color32::from_rgb(48, 38, 16),
                            egui::Color32::from_rgb(210, 153, 34),
                        ),
                        ToastLevel::Error => (
                            egui::Color32::from_rgb(56, 22, 22),
                            egui::Color32::from_rgb(248, 81, 73),
                        ),
                    };
                    egui::Frame::NONE
                        .fill(bg)
                        .stroke(egui::Stroke::new(1.0_f32, border))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(&toast.message);
                                if ui.small_button("×").clicked() {
                                    to_dismiss = Some(toast.id);
                                }
                            });
                        });
                    ui.add_space(4.0);
                }
            });
        });

    if let Some(id) = to_dismiss {
        app.toasts.dismiss(id);
    }
}
