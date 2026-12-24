//! Modal dialogs: Session Editor, Virtual Port Editor, Settings, and Command Palette.

use crate::app::{
    clamp_fps, ActiveDialog, PrivilegeMode, SerialBrokerApp, VportTransportKind, BAUD_PRESETS,
    DATA_BITS_OPTIONS, FLOW_CONTROL_OPTIONS, MAX_FPS, MIN_FPS, PARITY_OPTIONS, STOP_BITS_OPTIONS,
};
use crate::commands::{filter_commands, GuiCommand};
use crate::config::{
    clamp_terminal_font_size, FramingChoice, LineEndingChoice, DEFAULT_TERMINAL_FONT_SIZE,
    MAX_TERMINAL_FONT_SIZE, MIN_TERMINAL_FONT_SIZE,
};
use broker_core::platform::privilege::{
    current_username, manual_command_preview, run_privileged, Escalator, PrivilegeOutcome,
    PrivilegedAction, SecretPassword,
};
use broker_core::{VirtualPortKind, CONTRACT_VERSION};
use eframe::egui;
use std::path::PathBuf;

/// Render whichever modal dialog is currently active.
pub fn render_dialogs(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    let Some(mut dialog) = app.dialog.take() else {
        return;
    };

    let keep_open = match &mut dialog {
        ActiveDialog::SessionEditor { draft, is_new } => {
            render_session_editor(ctx, app, draft, *is_new)
        }
        ActiveDialog::VportEditor {
            draft,
            transport,
            pty_symlink,
            tcp_port,
            unix_path,
            token_input,
            editing_index,
        } => render_vport_editor(
            ctx,
            app,
            draft,
            transport,
            pty_symlink,
            tcp_port,
            unix_path,
            token_input,
            *editing_index,
        ),
        ActiveDialog::PrivilegePrompt {
            device,
            mode,
            password,
            use_pkexec,
            error,
            attempts,
        } => render_privilege_dialog(
            ctx, app, device, mode, password, use_pkexec, error, attempts,
        ),
        ActiveDialog::Settings => render_settings_dialog(ctx, app),
        ActiveDialog::CommandPalette { query } => render_command_palette(ctx, app, query),
    };

    if keep_open && app.dialog.is_none() {
        app.dialog = Some(dialog);
    }
}

fn render_session_editor(
    ctx: &egui::Context,
    app: &mut SerialBrokerApp,
    draft: &mut crate::config::SessionProfile,
    is_new: bool,
) -> bool {
    let mut open = true;
    let mut action_save = false;
    let mut action_save_and_connect = false;
    let mut action_delete = false;

    egui::Window::new(if is_new {
        "New Session"
    } else {
        "Edit Session"
    })
    .collapsible(false)
    .resizable(false)
    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
    .show(ctx, |ui| {
        egui::Grid::new("session_editor_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Session Name:");
                ui.text_edit_singleline(&mut draft.name);
                ui.end_row();

                ui.label("Port Path:");
                ui.horizontal(|ui| {
                    if ui.text_edit_singleline(&mut draft.port_path).changed() {
                        // Clear stale USB by-id binding when user types a custom port path
                        draft.stable_id = None;
                    }
                    egui::ComboBox::from_id_salt("sess_port_pick")
                        .selected_text("Pick")
                        .width(64.0)
                        .show_ui(ui, |ui| {
                            for p in &app.scanned_ports {
                                if ui.selectable_label(false, &p.port_name).clicked() {
                                    draft.port_path = p.port_name.clone();
                                    draft.stable_id = p.stable_id.clone();
                                }
                            }
                        });
                });
                ui.end_row();

                ui.label("USB Stable ID:");
                ui.checkbox(
                    &mut draft.prefer_stable_id,
                    "Bind by /dev/serial/by-id when available",
                );
                ui.end_row();

                ui.label("Baud Rate:");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut draft.baud_rate)
                            .range(1..=u32::MAX)
                            .speed(1000.0)
                            .suffix(" bps"),
                    );
                    egui::ComboBox::from_id_salt("sess_baud")
                        .selected_text("Presets")
                        .width(84.0)
                        .show_ui(ui, |ui| {
                            for &b in BAUD_PRESETS {
                                ui.selectable_value(&mut draft.baud_rate, b, format!("{b}"));
                            }
                        });
                });
                ui.end_row();

                ui.label("Data / Parity / Stop:");
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("sess_data_bits")
                        .width(48.0)
                        .selected_text(format!("{:?}", draft.data_bits))
                        .show_ui(ui, |ui| {
                            for &(val, lbl) in DATA_BITS_OPTIONS {
                                ui.selectable_value(&mut draft.data_bits, val, lbl);
                            }
                        });
                    egui::ComboBox::from_id_salt("sess_parity")
                        .width(64.0)
                        .selected_text(format!("{:?}", draft.parity))
                        .show_ui(ui, |ui| {
                            for &(val, lbl) in PARITY_OPTIONS {
                                ui.selectable_value(&mut draft.parity, val, lbl);
                            }
                        });
                    egui::ComboBox::from_id_salt("sess_stop")
                        .width(48.0)
                        .selected_text(format!("{:?}", draft.stop_bits))
                        .show_ui(ui, |ui| {
                            for &(val, lbl) in STOP_BITS_OPTIONS {
                                ui.selectable_value(&mut draft.stop_bits, val, lbl);
                            }
                        });
                });
                ui.end_row();

                ui.label("Flow Control:");
                egui::ComboBox::from_id_salt("sess_flow")
                    .selected_text(format!("{:?}", draft.flow_control))
                    .show_ui(ui, |ui| {
                        for &(val, lbl) in FLOW_CONTROL_OPTIONS {
                            ui.selectable_value(&mut draft.flow_control, val, lbl);
                        }
                    });
                ui.end_row();

                ui.label("Framing:");
                egui::ComboBox::from_id_salt("sess_framing")
                    .selected_text(format!("{:?}", draft.framing))
                    .show_ui(ui, |ui| {
                        for &c in &[
                            FramingChoice::Raw,
                            FramingChoice::Line,
                            FramingChoice::Cobs,
                            FramingChoice::LengthPrefix,
                        ] {
                            ui.selectable_value(&mut draft.framing, c, format!("{c:?}"));
                        }
                    });
                ui.end_row();

                ui.label("Line Ending:");
                egui::ComboBox::from_id_salt("sess_le")
                    .selected_text(format!("{:?}", draft.line_ending))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut draft.line_ending,
                            LineEndingChoice::Cr,
                            "CR (\\r)",
                        );
                        ui.selectable_value(
                            &mut draft.line_ending,
                            LineEndingChoice::Lf,
                            "LF (\\n)",
                        );
                        ui.selectable_value(
                            &mut draft.line_ending,
                            LineEndingChoice::CrLf,
                            "CRLF (\\r\\n)",
                        );
                    });
                ui.end_row();

                ui.label("Options:");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut draft.favorite, "Favorite ★");
                    ui.checkbox(&mut draft.local_echo, "Local Echo");
                    ui.checkbox(&mut draft.auto_connect, "Auto-connect on start");
                });
                ui.end_row();

                ui.label("Color Tag:");
                ui.horizontal(|ui| {
                    for &(rgb, name) in &[
                        ([56, 189, 248], "Blue"),
                        ([63, 185, 80], "Green"),
                        ([248, 81, 73], "Red"),
                        ([210, 153, 34], "Amber"),
                        ([163, 113, 247], "Purple"),
                    ] {
                        let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                        if ui
                            .selectable_label(
                                draft.color_tag == rgb,
                                egui::RichText::new("■").color(c),
                            )
                            .on_hover_text(name)
                            .clicked()
                        {
                            draft.color_tag = rgb;
                        }
                    }
                });
                ui.end_row();
            });

        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                open = false;
            }
            if ui.button("Save").clicked() {
                action_save = true;
                open = false;
            }
            if ui.button("Save & Connect").clicked() {
                action_save = true;
                action_save_and_connect = true;
                open = false;
            }
            if !is_new {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button(
                            egui::RichText::new("Delete Session")
                                .color(egui::Color32::from_rgb(248, 81, 73)),
                        )
                        .clicked()
                    {
                        action_delete = true;
                        open = false;
                    }
                });
            }
        });
    });

    if action_delete {
        if let Some(idx) = app.active_session_idx {
            app.delete_session(idx);
        }
        return false;
    }

    if action_save {
        if draft.name.trim().is_empty() {
            draft.name = draft.port_path.clone();
        }
        if is_new {
            app.config.sessions.push(draft.clone());
            let idx = app.config.sessions.len() - 1;
            app.select_session(idx);
        } else if let Some(idx) = app.active_session_idx {
            if idx < app.config.sessions.len() {
                app.config.sessions[idx] = draft.clone();
                app.mark_config_dirty();
            }
        }
        app.apply_framing(draft.framing);
        if app.session.is_connected() && !action_save_and_connect {
            app.apply_baud_rate(draft.baud_rate);
        }
        app.toasts
            .success(format!("Saved session '{}'", draft.name));
        if action_save_and_connect {
            if let Err(e) = app.connect() {
                app.toasts.error(format!("Connect failed: {e}"));
            }
        }
    }

    open
}

#[allow(clippy::too_many_arguments)]
fn render_vport_editor(
    ctx: &egui::Context,
    app: &mut SerialBrokerApp,
    draft: &mut crate::config::SavedVirtualPort,
    transport: &mut VportTransportKind,
    pty_symlink: &mut String,
    tcp_port: &mut u16,
    unix_path: &mut String,
    token_input: &mut String,
    editing_index: Option<usize>,
) -> bool {
    let mut open = true;
    let mut save = false;

    egui::Window::new(if editing_index.is_some() {
        "Edit Virtual Port"
    } else {
        "Add Virtual Port"
    })
    .collapsible(false)
    .resizable(false)
    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
    .show(ctx, |ui| {
        egui::Grid::new("vport_editor_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Port ID:");
                ui.text_edit_singleline(&mut draft.id);
                ui.end_row();

                ui.label("Transport:");
                ui.horizontal(|ui| {
                    if cfg!(unix) {
                        ui.radio_value(transport, VportTransportKind::Pty, "PTY (Serial)");
                    }
                    ui.radio_value(transport, VportTransportKind::Tcp, "TCP Loopback");
                    ui.radio_value(
                        transport,
                        VportTransportKind::Rfc2217,
                        "RFC2217 (ESP32 Flash)",
                    );
                    if cfg!(unix) {
                        ui.radio_value(transport, VportTransportKind::UnixSocket, "Unix Socket");
                    }
                });
                ui.end_row();

                match transport {
                    VportTransportKind::Pty => {
                        ui.label("PTY Symlink:");
                        ui.horizontal(|ui| {
                            ui.text_edit_singleline(pty_symlink);
                            let in_use = !pty_symlink.trim().is_empty()
                                && std::path::Path::new(pty_symlink.trim()).exists()
                                && !app.session.is_vport_active(&draft.id);
                            if in_use && ui.small_button("Pick Free").clicked() {
                                let base = draft.id.trim();
                                let mut n = 2usize;
                                while std::path::Path::new(&format!("/tmp/ttyV-{base}-{n}"))
                                    .exists()
                                {
                                    n += 1;
                                }
                                *pty_symlink = format!("/tmp/ttyV-{base}-{n}");
                            }
                        });
                    }
                    VportTransportKind::UnixSocket => {
                        ui.label("Socket Path:");
                        ui.text_edit_singleline(unix_path);
                    }
                    VportTransportKind::Tcp | VportTransportKind::Rfc2217 => {
                        ui.label("TCP Port:");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(tcp_port).range(1024..=65535));
                            if ui.small_button("Pick Free").clicked() {
                                *tcp_port = app.suggest_free_tcp_port();
                            }
                        });
                    }
                }
                ui.end_row();

                // Live conflict warning for TCP / RFC2217 / PTY
                let conflict_msg: Option<String> = match transport {
                    VportTransportKind::Tcp | VportTransportKind::Rfc2217 => {
                        let own_active = app.session.is_vport_active(&draft.id);
                        if !own_active
                            && std::net::TcpListener::bind(("127.0.0.1", *tcp_port)).is_err()
                        {
                            Some(format!(
                                "TCP port {tcp_port} is already in use — click 'Pick Free'"
                            ))
                        } else {
                            None
                        }
                    }
                    VportTransportKind::Pty => {
                        let p = pty_symlink.trim();
                        if !p.is_empty()
                            && std::path::Path::new(p).exists()
                            && !app.session.is_vport_active(&draft.id)
                        {
                            Some(format!("PTY '{p}' is already in use — click 'Pick Free'"))
                        } else {
                            None
                        }
                    }
                    VportTransportKind::UnixSocket => None,
                };
                if let Some(msg) = conflict_msg {
                    ui.label("");
                    ui.colored_label(egui::Color32::from_rgb(248, 81, 73), msg);
                    ui.end_row();
                }

                ui.label("Permissions:");
                ui.checkbox(&mut draft.read_only, "Read Only");
                ui.end_row();

                ui.label("Lifecycle:");
                ui.checkbox(&mut draft.auto_activate, "Auto-activate on connect ★");
                ui.end_row();

                if !matches!(
                    transport,
                    VportTransportKind::Pty | VportTransportKind::Rfc2217
                ) {
                    ui.label("Session Token (opt):");
                    ui.add(egui::TextEdit::singleline(token_input).password(true));
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut draft.remember_token, "Remember token on disk");
                    ui.end_row();
                }
            });

        ui.separator();
        ui.horizontal(|ui| {
            if ui.button("Cancel").clicked() {
                open = false;
            }
            if ui.button("Save Virtual Port").clicked() {
                save = true;
                open = false;
            }
        });
    });

    if save {
        draft.kind = match transport {
            VportTransportKind::Pty => VirtualPortKind::UnixPty {
                symlink_path: if pty_symlink.trim().is_empty() {
                    None
                } else {
                    Some(pty_symlink.trim().to_string())
                },
            },
            VportTransportKind::UnixSocket => VirtualPortKind::UnixSocket {
                path: unix_path.clone(),
            },
            VportTransportKind::Tcp => VirtualPortKind::TcpLoopback { port: *tcp_port },
            VportTransportKind::Rfc2217 => VirtualPortKind::Rfc2217 { port: *tcp_port },
        };
        draft.token = if token_input.trim().is_empty() {
            None
        } else {
            Some(token_input.clone())
        };
        match app.upsert_saved_vport(draft.clone(), editing_index) {
            Ok(()) => app
                .toasts
                .success(format!("Saved virtual port '{}'", draft.id)),
            Err(e) => app.toasts.error(format!("Save failed: {e}")),
        }
    }

    open
}

#[allow(clippy::too_many_arguments)]
fn render_privilege_dialog(
    ctx: &egui::Context,
    app: &mut SerialBrokerApp,
    device: &mut String,
    mode: &mut PrivilegeMode,
    password: &mut String,
    use_pkexec: &mut bool,
    error: &mut Option<String>,
    attempts: &mut u8,
) -> bool {
    let mut open = true;
    let mut submit = false;
    let user = current_username();

    let primary_action = match mode {
        PrivilegeMode::TempAcl => PrivilegedAction::GrantTempAcl {
            device: PathBuf::from(device.trim()),
        },
        PrivilegeMode::PermanentDialout => PrivilegedAction::AddUserToGroup {
            group: "dialout".to_string(),
        },
    };
    let preview = manual_command_preview(&primary_action, &user)
        .unwrap_or_else(|e| format!("Invalid device: {e}"));

    egui::Window::new(format!("Permission Required: {device}"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.label(format!(
                "User '{user}' does not have R/W permission to open '{device}'."
            ));
            ui.add_space(6.0);

            ui.radio_value(
                mode,
                PrivilegeMode::TempAcl,
                "Grant temporary R/W ACL for this port (recommended, instant)",
            );
            ui.radio_value(
                mode,
                PrivilegeMode::PermanentDialout,
                "Permanent: add user to 'dialout' group (+ temporary ACL now)",
            );

            ui.add_space(4.0);
            ui.small(format!("Command: {preview}"));
            ui.add_space(6.0);

            ui.checkbox(
                use_pkexec,
                "Use system Polkit dialog (pkexec) instead of password",
            );
            if !*use_pkexec {
                ui.horizontal(|ui| {
                    ui.label("Sudo password:");
                    let resp = ui.add(
                        egui::TextEdit::singleline(password)
                            .password(true)
                            .desired_width(220.0),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = true;
                    }
                });
                ui.small(
                    "Password is piped only to sudo stdin and cleared immediately. Never saved.",
                );
            }

            if let Some(ref err_msg) = error {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(248, 81, 73), err_msg);
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    password.clear();
                    open = false;
                }
                if ui.button("Copy Command").clicked() {
                    ctx.copy_text(preview.clone());
                    app.toasts.info("Copied sudo command to clipboard");
                }
                let can_submit = *use_pkexec || !password.is_empty();
                if ui
                    .add_enabled(
                        can_submit && *attempts < 3,
                        egui::Button::new("Grant & Connect"),
                    )
                    .clicked()
                {
                    submit = true;
                }
            });
        });

    if submit && *attempts < 3 {
        let pw_owned = std::mem::take(password);
        let escalator = if *use_pkexec {
            Escalator::Pkexec
        } else {
            Escalator::SudoStdin(SecretPassword::new(pw_owned.clone()))
        };

        let outcome = run_privileged(&primary_action, &user, escalator);
        match outcome {
            Ok(PrivilegeOutcome::Success { .. }) => {
                // If PermanentDialout was chosen, also grant temporary ACL so it works immediately
                if matches!(mode, PrivilegeMode::PermanentDialout) {
                    let acl = PrivilegedAction::GrantTempAcl {
                        device: PathBuf::from(device.trim()),
                    };
                    let esc2 = if *use_pkexec {
                        Escalator::Pkexec
                    } else {
                        Escalator::SudoStdin(SecretPassword::new(pw_owned))
                    };
                    let _ = run_privileged(&acl, &user, esc2);
                }
                app.toasts
                    .success(format!("Permissions granted for {device}"));
                open = false;
                if let Err(e) = app.connect() {
                    app.toasts.error(format!("Reconnect failed: {e}"));
                }
            }
            Ok(PrivilegeOutcome::WrongPassword) => {
                *attempts += 1;
                *error = Some(format!(
                    "Incorrect sudo password (attempt {}/3).",
                    *attempts
                ));
            }
            Ok(PrivilegeOutcome::NotInSudoers) => {
                *error = Some("User is not in sudoers. Use 'Copy Command' as root.".to_string());
            }
            Ok(PrivilegeOutcome::ToolMissing(tool)) => {
                *error = Some(format!(
                    "Required tool missing: {tool} (install `acl` package for setfacl)."
                ));
            }
            Ok(PrivilegeOutcome::Cancelled) => {
                *error = Some("Authentication cancelled.".to_string());
            }
            Ok(PrivilegeOutcome::Failed(msg)) => {
                *error = Some(format!("Command failed: {msg}"));
            }
            Err(e) => {
                *error = Some(format!("Validation error: {e}"));
            }
        }
    }

    open
}

fn render_settings_dialog(ctx: &egui::Context, app: &mut SerialBrokerApp) -> bool {
    let mut open = true;

    egui::Window::new("Settings")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.strong("General");
            if ui
                .checkbox(
                    &mut app.config.ui.auto_connect_last,
                    "Auto-connect last session on start",
                )
                .changed()
            {
                app.mark_config_dirty();
            }
            if ui
                .checkbox(
                    &mut app.config.ui.show_legacy_ports,
                    "Show legacy /dev/ttyS* ports",
                )
                .changed()
            {
                app.mark_config_dirty();
            }

            ui.separator();
            ui.strong("Advanced / Developer");
            if ui
                .checkbox(
                    &mut app.config.ui.mock_mode,
                    "Mock Mode (loopback driver, no hardware)",
                )
                .changed()
            {
                app.mark_config_dirty();
            }
            ui.horizontal(|ui| {
                ui.label("Terminal Font Size:");
                let mut font_size = app.config.ui.terminal_font_size;
                if ui
                    .add(
                        egui::Slider::new(
                            &mut font_size,
                            MIN_TERMINAL_FONT_SIZE..=MAX_TERMINAL_FONT_SIZE,
                        )
                        .step_by(0.5)
                        .suffix(" pt"),
                    )
                    .changed()
                {
                    app.config.ui.terminal_font_size = clamp_terminal_font_size(font_size);
                    app.mark_config_dirty();
                }
                if ui.small_button("Reset").clicked() {
                    app.config.ui.terminal_font_size = DEFAULT_TERMINAL_FONT_SIZE;
                    app.mark_config_dirty();
                }
            });
            ui.horizontal(|ui| {
                ui.label("UI Target FPS:");
                let mut fps = app.config.ui.target_fps as i32;
                if ui
                    .add(egui::Slider::new(&mut fps, MIN_FPS as i32..=MAX_FPS as i32))
                    .changed()
                {
                    app.config.ui.target_fps = clamp_fps(fps.max(0) as u32);
                    app.mark_config_dirty();
                }
            });
            ui.label(format!("Core Contract Version: {CONTRACT_VERSION}"));
            if ui.button("Export Diagnostics Bundle").clicked() {
                app.pending_command = Some(GuiCommand::ExportDiagnostics);
            }

            ui.separator();
            if ui.button("Close").clicked() {
                open = false;
            }
        });

    open
}

fn render_command_palette(
    ctx: &egui::Context,
    app: &mut SerialBrokerApp,
    query: &mut String,
) -> bool {
    let mut open = true;
    let mut chosen: Option<GuiCommand> = None;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        return false;
    }

    egui::Window::new("Command Palette")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 64.0))
        .default_width(420.0)
        .show(ctx, |ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text("Type a command...")
                    .desired_width(f32::INFINITY),
            );
            edit.request_focus();

            let matches = filter_commands(query);
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(first) = matches.first() {
                    chosen = Some(first.cmd);
                    open = false;
                }
            }

            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    for info in matches {
                        let label = if info.shortcut.is_empty() {
                            format!("[{}] {}", info.category, info.label)
                        } else {
                            format!("[{}] {}  ({})", info.category, info.label, info.shortcut)
                        };
                        if ui.selectable_label(false, label).clicked() {
                            chosen = Some(info.cmd);
                            open = false;
                        }
                    }
                });
        });

    if let Some(cmd) = chosen {
        app.pending_command = Some(cmd);
    }

    open
}
