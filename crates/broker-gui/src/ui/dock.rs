//! Bottom dock: compact 1-line Send bar (always accessible) + expandable Packet Log & Events Log.

use crate::app::SerialBrokerApp;
use crate::config::DockTab;
use crate::session::DisplayFormat;
use crate::terminal::LineEnding;
use crate::toast::ToastLevel;
use eframe::egui;

/// Render the bottom dock panel.
pub fn render_bottom_dock(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    let dock_open = app.config.ui.dock_open;

    egui::TopBottomPanel::bottom("bottom_dock")
        .resizable(dock_open)
        .default_height(if dock_open {
            app.config.ui.dock_height
        } else {
            34.0
        })
        .show(ctx, |ui| {
            // Dock header / 1-line send bar
            ui.horizontal(|ui| {
                let dock_toggle_text = if dock_open { "▾" } else { "▴" };
                if ui
                    .small_button(dock_toggle_text)
                    .on_hover_text("Toggle Bottom Dock (Ctrl+J)")
                    .clicked()
                {
                    app.config.ui.dock_open = !app.config.ui.dock_open;
                    app.mark_config_dirty();
                }

                if ui
                    .selectable_label(
                        dock_open && app.config.ui.active_dock == DockTab::Send,
                        "Send",
                    )
                    .clicked()
                {
                    app.config.ui.active_dock = DockTab::Send;
                    app.config.ui.dock_open = true;
                    app.mark_config_dirty();
                }
                if ui
                    .selectable_label(
                        dock_open && app.config.ui.active_dock == DockTab::PacketLog,
                        "Packet Log",
                    )
                    .clicked()
                {
                    app.config.ui.active_dock = DockTab::PacketLog;
                    app.config.ui.dock_open = true;
                    app.mark_config_dirty();
                }

                let unread = app.toasts.unread_events();
                let events_label = if unread > 0 {
                    format!("Events ({unread})")
                } else {
                    "Events".to_string()
                };
                if ui
                    .selectable_label(
                        dock_open && app.config.ui.active_dock == DockTab::Events,
                        events_label,
                    )
                    .clicked()
                {
                    app.config.ui.active_dock = DockTab::Events;
                    app.config.ui.dock_open = true;
                    app.toasts.mark_events_read();
                    app.mark_config_dirty();
                }

                ui.separator();

                // Always-visible 1-line Quick Send input
                let edit_resp = ui.add(
                    egui::TextEdit::singleline(&mut app.send_input)
                        .hint_text("Type command to send... (Enter)")
                        .desired_width(ui.available_width() - 60.0),
                );
                let send_pressed = (edit_resp.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui.button("Send").clicked();

                if send_pressed && !app.send_input.is_empty() {
                    let text = std::mem::take(&mut app.send_input);
                    app.config.push_send_history(text.clone());
                    app.mark_config_dirty();
                    let le: LineEnding = app.current_profile().line_ending.into();
                    let mut bytes = text.into_bytes();
                    bytes.extend_from_slice(le.terminal_enter_bytes());
                    if let Err(e) = app.send_raw_bytes(&bytes) {
                        app.toasts.warn(format!("Send failed: {e}"));
                    }
                    edit_resp.request_focus();
                }
            });

            if !dock_open {
                return;
            }

            ui.separator();

            match app.config.ui.active_dock {
                DockTab::Send => render_send_history_tab(ui, app),
                DockTab::PacketLog => render_packet_log_tab(ui, app),
                DockTab::Events => render_events_tab(ui, app),
            }
        });
}

fn render_send_history_tab(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.label("Recent commands:");
        if ui.small_button("Clear History").clicked() {
            app.config.send_history.clear();
            app.mark_config_dirty();
        }
    });
    let mut resend: Option<String> = None;
    egui::ScrollArea::vertical()
        .id_salt("send_history_scroll")
        .show(ui, |ui| {
            for cmd in app.config.send_history.iter().rev() {
                if ui.selectable_label(false, cmd).clicked() {
                    resend = Some(cmd.clone());
                }
            }
        });
    if let Some(cmd) = resend {
        app.send_input = cmd;
    }
}

fn render_packet_log_tab(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.label("Display:");
        ui.radio_value(&mut app.display_format, DisplayFormat::Raw, "Raw");
        ui.radio_value(&mut app.display_format, DisplayFormat::Hex, "Hex");
        ui.radio_value(&mut app.display_format, DisplayFormat::Ascii, "ASCII");
        ui.separator();
        ui.label("Filter:");
        ui.text_edit_singleline(&mut app.filter_text);
        if ui.button("Clear").clicked() {
            app.session.logs.clear();
        }
    });

    ui.separator();

    egui::ScrollArea::vertical()
        .id_salt("packet_log_scroll")
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = true;
            let logs = app.filtered_logs();
            for log in logs {
                ui.label(&log);
            }
        });
}

fn render_events_tab(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.label("Application & Engine Events");
        if ui.small_button("Clear").clicked() {
            app.toasts.clear_events();
        }
    });
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("events_log_scroll")
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for ev in app.toasts.events() {
                let (tag, color) = match ev.level {
                    ToastLevel::Info => ("[INFO]", egui::Color32::from_rgb(139, 148, 158)),
                    ToastLevel::Success => ("[OK]", egui::Color32::from_rgb(63, 185, 80)),
                    ToastLevel::Warning => ("[WARN]", egui::Color32::from_rgb(210, 153, 34)),
                    ToastLevel::Error => ("[ERR]", egui::Color32::from_rgb(248, 81, 73)),
                };
                ui.horizontal(|ui| {
                    ui.colored_label(color, tag);
                    ui.label(&ev.message);
                });
            }
        });
}
