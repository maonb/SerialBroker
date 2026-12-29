//! Activity Rail and single collapsible sidebar (Sessions, Ports, Virtual Ports).

use crate::app::{vport_kind_summary, ActiveDialog, SerialBrokerApp, VportTransportKind};
use crate::commands::GuiCommand;
use crate::config::{RailTab, SavedVirtualPort};
use crate::session::VirtualPortRuntime;
use broker_core::VirtualPortKind;
use eframe::egui;
use std::path::Path;
use std::time::Instant;

/// Render the 40px Activity Rail and (when open) the single left sidebar.
pub fn render_sidebar_and_rail(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    // 40px Activity Rail
    egui::SidePanel::left("activity_rail")
        .resizable(false)
        .exact_width(42.0)
        .show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                rail_button(ui, app, RailTab::Sessions, "S", "Sessions");
                ui.add_space(4.0);
                rail_button(ui, app, RailTab::Ports, "P", "Detected Ports");
                ui.add_space(4.0);
                rail_button(ui, app, RailTab::VirtualPorts, "V", "Virtual Ports");

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    ui.add_space(6.0);
                    if ui
                        .add_sized([30.0, 30.0], egui::Button::new("⚙"))
                        .on_hover_text("Settings (Ctrl+,)")
                        .clicked()
                    {
                        app.pending_command = Some(GuiCommand::OpenSettings);
                    }
                });
            });
        });

    if !app.config.ui.sidebar_open {
        return;
    }

    egui::SidePanel::left("main_sidebar")
        .default_width(app.config.ui.sidebar_width)
        .min_width(220.0)
        .max_width(420.0)
        .show(ctx, |ui| match app.config.ui.active_rail {
            RailTab::Sessions => render_sessions_pane(ui, app),
            RailTab::Ports => render_ports_pane(ui, app),
            RailTab::VirtualPorts => render_vports_pane(ui, app),
        });
}

fn rail_button(
    ui: &mut egui::Ui,
    app: &mut SerialBrokerApp,
    tab: RailTab,
    label: &str,
    tooltip: &str,
) {
    let selected = app.config.ui.sidebar_open && app.config.ui.active_rail == tab;
    let resp = ui
        .add_sized(
            [30.0, 30.0],
            egui::SelectableLabel::new(selected, egui::RichText::new(label).strong()),
        )
        .on_hover_text(tooltip);
    if resp.clicked() {
        if selected {
            app.config.ui.sidebar_open = false;
        } else {
            app.config.ui.active_rail = tab;
            app.config.ui.sidebar_open = true;
        }
        app.mark_config_dirty();
    }
}

fn sidebar_close_button(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    if ui
        .small_button("×")
        .on_hover_text("Close Sidebar (Ctrl+B)")
        .clicked()
    {
        app.config.ui.sidebar_open = false;
        app.mark_config_dirty();
    }
}

fn render_sessions_pane(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.heading("Sessions");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            sidebar_close_button(ui, app);
            if ui.button("+ New").clicked() {
                app.pending_command = Some(GuiCommand::NewSession);
            }
        });
    });

    ui.add(
        egui::TextEdit::singleline(&mut app.session_filter)
            .hint_text("Filter sessions...")
            .desired_width(f32::INFINITY),
    );
    ui.separator();

    let filter = app.session_filter.to_lowercase();
    let mut action_connect: Option<usize> = None;
    let mut action_select: Option<usize> = None;
    let mut action_edit: Option<usize> = None;
    let mut action_duplicate: Option<usize> = None;
    let mut action_delete: Option<usize> = None;
    let mut action_copy_cli: Option<String> = None;

    egui::ScrollArea::vertical().show(ui, |ui| {
        if app.config.sessions.is_empty() {
            ui.label("No saved sessions yet.");
            ui.small("Click '+ New' to save a PuTTY-style session profile.");
            return;
        }

        for (idx, sess) in app.config.sessions.iter().enumerate() {
            if !filter.is_empty()
                && !sess.name.to_lowercase().contains(&filter)
                && !sess.port_path.to_lowercase().contains(&filter)
            {
                continue;
            }
            let is_selected = app.active_session_idx == Some(idx);
            let tag =
                egui::Color32::from_rgb(sess.color_tag[0], sess.color_tag[1], sess.color_tag[2]);

            let resp = egui::Frame::NONE
                .fill(if is_selected {
                    egui::Color32::from_rgb(33, 42, 54)
                } else {
                    egui::Color32::from_rgb(22, 27, 34)
                })
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    if is_selected {
                        tag
                    } else {
                        egui::Color32::from_rgb(48, 54, 61)
                    },
                ))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(6, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(tag, "■");
                        if sess.favorite {
                            ui.colored_label(egui::Color32::from_rgb(235, 195, 65), "★");
                        }
                        ui.strong(&sess.name);
                        let lock_pid = sess
                            .stable_id
                            .as_deref()
                            .filter(|_| sess.prefer_stable_id)
                            .and_then(|st| app.cached_lock_holder_pid(st))
                            .or_else(|| app.cached_lock_holder_pid(&sess.port_path));
                        if let Some(pid) = lock_pid {
                            if pid == std::process::id() {
                                ui.colored_label(
                                    egui::Color32::from_rgb(63, 185, 80),
                                    "[THIS APP]",
                                );
                            } else {
                                ui.colored_label(
                                    egui::Color32::from_rgb(210, 153, 34),
                                    format!("[OPEN: PID {pid}]"),
                                );
                            }
                        }
                    });
                    ui.small(format!(
                        "{} · {} {} · {} vport(s)",
                        sess.port_path,
                        sess.baud_rate,
                        sess.serial_short_label(),
                        sess.virtual_ports.len()
                    ));
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        if ui.small_button("Connect").clicked() {
                            action_connect = Some(idx);
                        }
                        if ui.small_button("Edit").clicked() {
                            action_edit = Some(idx);
                        }
                        if ui.small_button("Del").clicked() {
                            action_delete = Some(idx);
                        }
                    });
                })
                .response
                .interact(egui::Sense::click());
            ui.add_space(4.0);

            if resp.double_clicked() {
                action_connect = Some(idx);
            } else if resp.clicked() {
                action_select = Some(idx);
            }

            resp.context_menu(|ui| {
                if ui.button("Connect").clicked() {
                    action_connect = Some(idx);
                    ui.close_menu();
                }
                if ui.button("Edit...").clicked() {
                    action_edit = Some(idx);
                    ui.close_menu();
                }
                if ui.button("Duplicate").clicked() {
                    action_duplicate = Some(idx);
                    ui.close_menu();
                }
                if ui.button("Copy as CLI").clicked() {
                    action_copy_cli = Some(sess.to_cli_command());
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Delete").clicked() {
                    action_delete = Some(idx);
                    ui.close_menu();
                }
            });
        }
    });

    if let Some(idx) = action_select {
        app.select_session(idx);
    }
    if let Some(idx) = action_connect {
        app.select_session(idx);
        if let Err(e) = app.connect() {
            app.toasts.error(format!("Connect failed: {e}"));
        }
    }
    if let Some(idx) = action_edit {
        app.select_session(idx);
        let draft = app.config.sessions[idx].clone();
        app.dialog = Some(ActiveDialog::SessionEditor {
            draft,
            is_new: false,
        });
    }
    if let Some(idx) = action_duplicate {
        let mut dup = app.config.sessions[idx].clone();
        dup.id = format!("{}-copy", dup.id);
        dup.name = format!("{} (Copy)", dup.name);
        app.config.sessions.push(dup);
        app.mark_config_dirty();
    }
    if let Some(idx) = action_delete {
        app.delete_session(idx);
    }
    if let Some(cli) = action_copy_cli {
        ui.ctx().copy_text(cli);
        app.toasts.info("Copied serialbroker CLI command");
    }
}

fn render_ports_pane(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.heading("Ports");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            sidebar_close_button(ui, app);
            if ui.button("Refresh").clicked() {
                app.refresh_ports();
            }
        });
    });

    if ui
        .checkbox(&mut app.config.ui.show_legacy_ports, "Show legacy ttyS*")
        .changed()
    {
        app.mark_config_dirty();
    }
    ui.separator();

    let show_legacy = app.config.ui.show_legacy_ports;
    let mut picked: Option<(String, Option<String>, bool)> = None;

    egui::ScrollArea::vertical().show(ui, |ui| {
        for port in &app.scanned_ports {
            let is_legacy = port.port_name.starts_with("/dev/ttyS")
                && port.adapter_hint.is_none()
                && port.stable_id.is_none();
            if is_legacy && !show_legacy {
                continue;
            }

            let needs_perm = !app.cached_has_rw_access(&port.port_name);
            let holder = app.cached_lock_holder_pid(&port.port_name);
            let my_pid = std::process::id();
            let status_suffix = match holder {
                Some(pid) if pid == my_pid => " [THIS APP]".to_string(),
                Some(pid) => format!(" [IN USE: PID {pid}]"),
                None if needs_perm => " [LOCK]".to_string(),
                None => String::new(),
            };
            let friendly = if let Some(ref hint) = port.adapter_hint {
                format!("{hint} — {}{status_suffix}", port.port_name)
            } else {
                format!("{}{status_suffix}", port.port_name)
            };

            let resp = ui
                .selectable_label(app.current_profile().port_path == port.port_name, &friendly)
                .on_hover_text(port.stable_id.as_deref().unwrap_or(&port.description));
            if resp.double_clicked() {
                picked = Some((port.port_name.clone(), port.stable_id.clone(), true));
            } else if resp.clicked() {
                picked = Some((port.port_name.clone(), port.stable_id.clone(), false));
            }
        }
    });

    if let Some((path, stable, do_connect)) = picked {
        app.active_session_idx = None;
        app.adhoc_profile.port_path = path;
        app.adhoc_profile.stable_id = stable;
        if do_connect {
            if let Err(e) = app.connect() {
                app.toasts.error(format!("Connect failed: {e}"));
            }
        }
    }
}

fn render_vports_pane(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.horizontal(|ui| {
        ui.heading("Virtual Ports");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            sidebar_close_button(ui, app);
            if ui.button("+ Add").clicked() {
                let tcp_port = app.suggest_free_tcp_port();
                let slug = session_vport_slug(app.current_profile());
                let existing_ids: Vec<&str> = app
                    .current_profile()
                    .virtual_ports
                    .iter()
                    .map(|v| v.id.as_str())
                    .collect();
                let mut candidate = slug.clone();
                let mut suffix = 2usize;
                while existing_ids.contains(&candidate.as_str())
                    || Path::new(&format!("/tmp/ttyV-{candidate}")).exists()
                {
                    candidate = format!("{slug}-{suffix}");
                    suffix += 1;
                }
                let default_id = candidate;
                let pty_symlink = format!("/tmp/ttyV-{default_id}");
                let (transport, default_kind) = if cfg!(unix) {
                    (
                        VportTransportKind::Pty,
                        VirtualPortKind::UnixPty {
                            symlink_path: Some(pty_symlink.clone()),
                        },
                    )
                } else {
                    (
                        VportTransportKind::Tcp,
                        VirtualPortKind::TcpLoopback { port: tcp_port },
                    )
                };
                app.dialog = Some(ActiveDialog::VportEditor {
                    draft: SavedVirtualPort {
                        id: default_id.clone(),
                        kind: default_kind,
                        read_only: false,
                        auto_activate: true,
                        was_active: false,
                        remember_token: false,
                        token: None,
                    },
                    transport,
                    pty_symlink,
                    tcp_port,
                    unix_path: format!("/tmp/serialbroker-{default_id}.sock"),
                    token_input: String::new(),
                    editing_index: None,
                    conflict_msg: None,
                    last_conflict_key: None,
                    last_conflict_at: Instant::now(),
                });
            }
        });
    });

    ui.horizontal(|ui| {
        if ui.small_button("Activate all").clicked() {
            app.activate_all_vports();
        }
        if ui.small_button("Deactivate all").clicked() {
            app.deactivate_all_vports();
        }
    });
    ui.separator();

    let vports = app.current_profile().virtual_ports.clone();
    let mut toggle_id: Option<String> = None;
    let mut edit_idx: Option<usize> = None;
    let mut delete_id: Option<String> = None;
    let mut copy_text: Option<(String, &'static str)> = None;

    egui::ScrollArea::vertical().show(ui, |ui| {
        if vports.is_empty() {
            ui.label("No saved virtual ports.");
            ui.small(
                "Virtual ports are saved with your session and can be toggled on with 1 click.",
            );
            return;
        }

        for (idx, vp) in vports.iter().enumerate() {
            let rt_state = app.session.vport_state(&vp.id);
            let is_active = matches!(rt_state, VirtualPortRuntime::Active { .. });
            let (badge, default_ep, cli_cmd) = vport_kind_summary(&vp.kind);
            let display_ep = match &rt_state {
                VirtualPortRuntime::Active { endpoint_label } => endpoint_label.clone(),
                _ => default_ep,
            };

            let border = match &rt_state {
                VirtualPortRuntime::Active { .. } => egui::Color32::from_rgb(63, 185, 80),
                VirtualPortRuntime::Suspended => egui::Color32::from_rgb(210, 153, 34),
                VirtualPortRuntime::Error(_) => egui::Color32::from_rgb(248, 81, 73),
                VirtualPortRuntime::Inactive => egui::Color32::from_rgb(48, 54, 61),
            };

            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(22, 27, 34))
                .stroke(egui::Stroke::new(1.0_f32, border))
                .corner_radius(5.0)
                .inner_margin(6.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Painted LED status indicator (avoids missing Unicode glyph boxes)
                        let (led_color, led_glow, led_tip) = match &rt_state {
                            VirtualPortRuntime::Active { .. } => (
                                egui::Color32::from_rgb(63, 185, 80),
                                Some(egui::Color32::from_rgba_unmultiplied(63, 185, 80, 70)),
                                "Active (listening)",
                            ),
                            VirtualPortRuntime::Suspended => (
                                egui::Color32::from_rgb(210, 153, 34),
                                Some(egui::Color32::from_rgba_unmultiplied(210, 153, 34, 60)),
                                "Suspended (will restore on connect)",
                            ),
                            VirtualPortRuntime::Error(_) => (
                                egui::Color32::from_rgb(248, 81, 73),
                                Some(egui::Color32::from_rgba_unmultiplied(248, 81, 73, 70)),
                                "Error",
                            ),
                            VirtualPortRuntime::Inactive => {
                                (egui::Color32::from_rgb(90, 98, 110), None, "Inactive")
                            }
                        };
                        let (led_rect, led_resp) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        let center = led_rect.center();
                        if let Some(glow) = led_glow {
                            ui.painter().circle_filled(center, 6.5, glow);
                        }
                        ui.painter().circle_filled(center, 4.0, led_color);
                        led_resp.on_hover_text(led_tip);

                        let toggle_btn = if is_active {
                            egui::Button::new(
                                egui::RichText::new("ON")
                                    .color(egui::Color32::WHITE)
                                    .small()
                                    .strong(),
                            )
                            .fill(egui::Color32::from_rgb(35, 134, 54))
                        } else {
                            egui::Button::new(egui::RichText::new("OFF").small())
                        };
                        if ui
                            .add(toggle_btn)
                            .on_hover_text("Toggle virtual port (auto-connects if needed)")
                            .clicked()
                        {
                            toggle_id = Some(vp.id.clone());
                        }
                        ui.strong(&vp.id);
                        ui.small(format!("[{badge}]"));
                        if vp.read_only {
                            ui.small("[RO]");
                        }
                        if vp.auto_activate {
                            ui.colored_label(egui::Color32::from_rgb(235, 195, 65), "★")
                                .on_hover_text("Auto-activates on connect");
                        }
                    });

                    ui.small(&display_ep);
                    if let VirtualPortRuntime::Suspended = rt_state {
                        ui.colored_label(
                            egui::Color32::from_rgb(210, 153, 34),
                            "Suspended (will restore on connect)",
                        );
                    } else if let VirtualPortRuntime::Error(err) = rt_state {
                        ui.colored_label(egui::Color32::from_rgb(248, 81, 73), err);
                    }

                    ui.horizontal(|ui| {
                        if ui
                            .small_button("Copy")
                            .on_hover_text("Copy endpoint")
                            .clicked()
                        {
                            copy_text = Some((display_ep.clone(), "Copied endpoint"));
                        }
                        if ui
                            .small_button("CLI")
                            .on_hover_text("Copy client command")
                            .clicked()
                        {
                            copy_text = Some((cli_cmd.clone(), "Copied client command"));
                        }
                        if ui.small_button("Edit").clicked() {
                            edit_idx = Some(idx);
                        }
                        if ui.small_button("Del").clicked() {
                            delete_id = Some(vp.id.clone());
                        }
                    });
                });
            ui.add_space(4.0);
        }
    });

    if let Some(id) = toggle_id {
        app.toggle_saved_virtual_port(&id);
    }
    if let Some(idx) = edit_idx {
        let vp = vports[idx].clone();
        let (transport, pty_symlink, tcp_port, unix_path) = match &vp.kind {
            VirtualPortKind::UnixPty { symlink_path } => (
                VportTransportKind::Pty,
                symlink_path
                    .clone()
                    .unwrap_or_else(|| format!("/tmp/ttyV-{}", vp.id)),
                2999,
                format!("/tmp/serialbroker-{}.sock", vp.id),
            ),
            VirtualPortKind::UnixSocket { path } => (
                VportTransportKind::UnixSocket,
                format!("/tmp/ttyV-{}", vp.id),
                2999,
                path.clone(),
            ),
            VirtualPortKind::TcpLoopback { port } => (
                VportTransportKind::Tcp,
                format!("/tmp/ttyV-{}", vp.id),
                *port,
                format!("/tmp/serialbroker-{}.sock", vp.id),
            ),
            VirtualPortKind::Rfc2217 { port } => (
                VportTransportKind::Rfc2217,
                format!("/tmp/ttyV-{}", vp.id),
                *port,
                format!("/tmp/serialbroker-{}.sock", vp.id),
            ),
            VirtualPortKind::NamedPipe { .. } => (
                VportTransportKind::Tcp,
                format!("/tmp/ttyV-{}", vp.id),
                2999,
                format!("/tmp/serialbroker-{}.sock", vp.id),
            ),
        };
        let token_input = vp.token.clone().unwrap_or_default();
        app.dialog = Some(ActiveDialog::VportEditor {
            draft: vp,
            transport,
            pty_symlink,
            tcp_port,
            unix_path,
            token_input,
            editing_index: Some(idx),
            conflict_msg: None,
            last_conflict_key: None,
            last_conflict_at: Instant::now(),
        });
    }
    if let Some(id) = delete_id {
        app.delete_saved_vport(&id);
        app.toasts.info(format!("Deleted virtual port '{id}'"));
    }
    if let Some((text, msg)) = copy_text {
        ui.ctx().copy_text(text);
        app.toasts.info(msg);
    }
}

/// Build a clean, lowercase alphanumeric slug from the session name or port basename
/// so virtual ports automatically get distinct, recognizable names (e.g. `k3`, `acm0`).
fn session_vport_slug(profile: &crate::config::SessionProfile) -> String {
    let source = if profile.name.trim().is_empty() || profile.name == "Quick Connect" {
        Path::new(&profile.port_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("vport")
    } else {
        profile.name.as_str()
    };
    let slug: String = source
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if slug.is_empty() {
        "vport".to_string()
    } else {
        slug.chars().take(18).collect()
    }
}
