//! Bottom dock: compact 1-line Send bar (always accessible) + expandable Packet Log & Events Log.

use crate::app::{
    encode_send_payload, format_hex_preview, SendLineEnding, SendMode, SerialBrokerApp,
};
use crate::config::DockTab;
use crate::session::DisplayFormat;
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

                // Mode selector: Text / Escaped / Hex
                let prev_mode = app.send_mode;
                ui.selectable_value(&mut app.send_mode, SendMode::Text, "Text")
                    .on_hover_text("Send plain UTF-8 text");
                ui.selectable_value(&mut app.send_mode, SendMode::Escaped, "Esc")
                    .on_hover_text(r"Send escaped string (\r, \n, \t, \0, \a, \b, \e, \\, \xHH)");
                ui.selectable_value(&mut app.send_mode, SendMode::Hex, "Hex")
                    .on_hover_text("Send raw hex bytes (e.g. 01 03 00 00 00 02 C4 0B)");
                if app.send_mode != prev_mode {
                    if app.send_mode == SendMode::Hex {
                        app.last_text_line_ending = app.send_line_ending;
                        app.send_line_ending = SendLineEnding::None;
                    } else if prev_mode == SendMode::Hex
                        && app.send_line_ending == SendLineEnding::None
                    {
                        app.send_line_ending = app.last_text_line_ending;
                    }
                }

                // Line ending selector
                egui::ComboBox::from_id_salt("send_line_ending")
                    .selected_text(app.send_line_ending.label())
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for le in [
                            SendLineEnding::None,
                            SendLineEnding::Lf,
                            SendLineEnding::Cr,
                            SendLineEnding::CrLf,
                        ] {
                            ui.selectable_value(&mut app.send_line_ending, le, le.label());
                        }
                    });

                // Always-visible 1-line Quick Send input
                let hint = match app.send_mode {
                    SendMode::Text => "Type text to send... (Enter)",
                    SendMode::Escaped => r"Type escaped e.g. AT\r\n or \x02... (Enter)",
                    SendMode::Hex => "Hex bytes e.g. 01 03 00 00 00 02 C4 0B (Enter)",
                };
                let edit_resp = ui.add(
                    egui::TextEdit::singleline(&mut app.send_input)
                        .hint_text(hint)
                        .desired_width((ui.available_width() - 56.0).max(80.0)),
                );
                let send_pressed = (edit_resp.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    || ui.button("Send").clicked();

                if send_pressed && !app.send_input.is_empty() {
                    app.send_current_input(!app.send_repeat_enabled);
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
    // Live payload byte preview & validation
    ui.horizontal(|ui| {
        if app.send_input.is_empty() {
            ui.weak("Preview: (empty)");
        } else {
            match encode_send_payload(&app.send_input, app.send_mode, app.send_line_ending) {
                Ok(bytes) => {
                    let preview = format_hex_preview(&bytes, 32);
                    ui.colored_label(
                        egui::Color32::from_rgb(63, 185, 80),
                        format!("Preview ({} B): {preview}", bytes.len()),
                    );
                }
                Err(err) => {
                    ui.colored_label(
                        egui::Color32::from_rgb(248, 81, 73),
                        format!("Invalid: {err}"),
                    );
                }
            }
        }
    });

    // Repeat controls & actions
    ui.horizontal(|ui| {
        let was_enabled = app.send_repeat_enabled;
        ui.checkbox(&mut app.send_repeat_enabled, "Auto Repeat");
        ui.add(
            egui::DragValue::new(&mut app.send_repeat_ms)
                .range(10..=600_000)
                .speed(10.0)
                .suffix(" ms"),
        );
        if app.send_repeat_enabled && !was_enabled {
            app.next_repeat_at = std::time::Instant::now();
        }
        ui.separator();
        if ui.small_button("Clear Input").clicked() {
            app.send_input.clear();
        }
        if ui.small_button("Clear History").clicked() {
            app.config.send_history.clear();
            app.mark_config_dirty();
        }
    });

    ui.separator();
    ui.label("Recent commands:");

    let mut load_cmd: Option<String> = None;
    let mut send_now_cmd: Option<String> = None;
    egui::ScrollArea::vertical()
        .id_salt("send_history_scroll")
        .show(ui, |ui| {
            for cmd in app.config.send_history.iter().rev() {
                ui.horizontal(|ui| {
                    if ui
                        .small_button("▶")
                        .on_hover_text("Send immediately with current mode/ending")
                        .clicked()
                    {
                        send_now_cmd = Some(cmd.clone());
                    }
                    if ui.selectable_label(false, cmd).clicked() {
                        load_cmd = Some(cmd.clone());
                    }
                });
            }
        });
    if let Some(cmd) = load_cmd {
        app.send_input = cmd;
    }
    if let Some(cmd) = send_now_cmd {
        let prev = std::mem::replace(&mut app.send_input, cmd);
        app.send_current_input(false);
        app.send_input = prev;
    }
}

fn render_packet_log_tab(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.label("Display:");
        ui.radio_value(&mut app.display_format, DisplayFormat::Raw, "Raw");
        ui.radio_value(&mut app.display_format, DisplayFormat::Hex, "Hex");
        ui.radio_value(&mut app.display_format, DisplayFormat::Ascii, "ASCII");
        ui.separator();
        if ui
            .checkbox(&mut app.config.ui.packet_log_wrap, "Wrap")
            .on_hover_text("Wrap long packets inside viewport (OFF for horizontal scroll)")
            .changed()
        {
            app.mark_config_dirty();
        }
        ui.separator();
        ui.label("Filter:");
        ui.text_edit_singleline(&mut app.filter_text);
        if ui.button("Clear").clicked() {
            app.session.clear_logs();
        }
    });

    ui.separator();

    let wrap = app.config.ui.packet_log_wrap;
    let logs_len = app.filtered_logs_cached().len();
    let scroll = if wrap {
        egui::ScrollArea::vertical()
    } else {
        egui::ScrollArea::both()
    };
    if wrap {
        scroll
            .id_salt("packet_log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                ui.style_mut().interaction.selectable_labels = true;
                let logs = app.filtered_logs_cached();
                // Cap directly laid-out wrapped labels to the latest 250 entries so
                // full 1000-entry wrapped layout never stalls 60 FPS rendering.
                let start = logs.len().saturating_sub(250);
                if start > 0 {
                    ui.weak(format!(
                        "Showing latest 250 of {} matching packets (turn off Wrap for virtualized full scroll)",
                        logs.len()
                    ));
                }
                for log in &logs[start..] {
                    ui.add(egui::Label::new(log).wrap());
                }
            });
    } else {
        let row_h = ui.text_style_height(&egui::TextStyle::Body).max(16.0);
        scroll
            .id_salt("packet_log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show_rows(ui, row_h, logs_len.max(1), |ui, row_range| {
                ui.style_mut().interaction.selectable_labels = true;
                let logs = app.filtered_logs_cached();
                if logs.is_empty() {
                    return;
                }
                for idx in row_range {
                    if let Some(log) = logs.get(idx) {
                        ui.add(egui::Label::new(log).wrap_mode(egui::TextWrapMode::Extend));
                    }
                }
            });
    }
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
