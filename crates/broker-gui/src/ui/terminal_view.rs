//! Central workspace: Welcome view (when disconnected & empty) and VT100 Terminal pane.

use crate::app::{ActiveDialog, SerialBrokerApp};
use crate::commands::GuiCommand;
use crate::config::clamp_terminal_font_size;
use crate::terminal::{
    encode_terminal_event_with_mode, LineEnding, SearchHighlight, TermPos, TerminalBuffer,
    TerminalInputAction, MAX_TERM_COLS, MAX_TERM_ROWS, MIN_TERM_COLS, MIN_TERM_ROWS, TERMINAL_BG,
};
use broker_core::platform::active_lock_holder_pid;
use eframe::egui;

/// Render the central workspace (Welcome view or live VT100 terminal).
pub fn render_central_workspace(ctx: &egui::Context, app: &mut SerialBrokerApp) {
    egui::CentralPanel::default().show(ctx, |ui| {
        if app.config.ui.mock_mode {
            egui::Frame::NONE
                .fill(egui::Color32::from_rgb(72, 50, 12))
                .stroke(egui::Stroke::new(
                    1.0_f32,
                    egui::Color32::from_rgb(210, 153, 34),
                ))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(245, 200, 80),
                            "MOCK MODE ACTIVE — using simulated loopback instead of real UART hardware.",
                        );
                        if ui.small_button("Disable Mock Mode").clicked() {
                            if app.session.is_connected() {
                                app.disconnect();
                            }
                            app.config.ui.mock_mode = false;
                            app.toasts.info("Switched to real hardware UART mode");
                        }
                    });
                });
            ui.add_space(4.0);
        }

        let show_welcome = !app.is_terminal_visible();

        if show_welcome {
            render_welcome_view(ui, app);
        } else {
            render_terminal_pane(ctx, ui, app);
        }
    });
}

fn render_welcome_view(ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    ui.add_space(16.0);
    ui.heading("Welcome to SerialBroker");
    ui.label("Double-click a saved session or quick-connect to a detected serial port.");
    ui.add_space(16.0);

    let mut connect_session_idx: Option<usize> = None;
    let mut edit_session_idx: Option<usize> = None;
    let mut delete_session_idx: Option<usize> = None;
    let mut quick_connect_port: Option<(String, Option<String>)> = None;

    ui.columns(3, |cols| {
        // Column 1: Saved Sessions
        cols[0].group(|ui| {
            ui.strong("Saved Sessions");
            ui.separator();
            if app.config.sessions.is_empty() {
                ui.label("No saved sessions yet.");
                if ui.button("+ Create First Session").clicked() {
                    app.pending_command = Some(GuiCommand::NewSession);
                }
            } else {
                for (idx, sess) in app.config.sessions.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let c = egui::Color32::from_rgb(
                            sess.color_tag[0],
                            sess.color_tag[1],
                            sess.color_tag[2],
                        );
                        ui.colored_label(c, "■");
                        if ui.button(&sess.name).clicked() {
                            connect_session_idx = Some(idx);
                        }
                        if let Some(pid) = active_lock_holder_pid(sess.effective_port_path()) {
                            if pid != std::process::id() {
                                ui.colored_label(
                                    egui::Color32::from_rgb(210, 153, 34),
                                    format!("[PID {pid}]"),
                                );
                            }
                        }
                        if ui.small_button("Edit").clicked() {
                            edit_session_idx = Some(idx);
                        }
                        if ui.small_button("Del").clicked() {
                            delete_session_idx = Some(idx);
                        }
                    });
                    ui.small(format!(
                        "  {} · {} ({} vports)",
                        sess.port_path,
                        sess.baud_rate,
                        sess.virtual_ports.len()
                    ));
                    ui.add_space(4.0);
                }
            }
        });

        // Column 2: Detected Ports
        cols[1].group(|ui| {
            ui.horizontal(|ui| {
                ui.strong("Detected Ports");
                if ui.small_button("Refresh").clicked() {
                    app.refresh_ports();
                }
            });
            ui.separator();
            let mut shown = 0;
            for port in &app.scanned_ports {
                let is_legacy = port.port_name.starts_with("/dev/ttyS")
                    && port.adapter_hint.is_none()
                    && port.stable_id.is_none();
                if is_legacy && !app.config.ui.show_legacy_ports {
                    continue;
                }
                shown += 1;
                let label = if let Some(ref hint) = port.adapter_hint {
                    format!("{hint} ({})", port.port_name)
                } else {
                    port.port_name.clone()
                };
                if ui.button(label).clicked() {
                    quick_connect_port = Some((port.port_name.clone(), port.stable_id.clone()));
                }
            }
            if shown == 0 {
                ui.label("No USB/serial adapters detected.");
            }
        });

        // Column 3: Get Started & Shortcuts
        cols[2].group(|ui| {
            ui.strong("Quick Actions");
            ui.separator();
            if ui.button("New Session... (Ctrl+Shift+N)").clicked() {
                app.pending_command = Some(GuiCommand::NewSession);
            }
            if ui.button("Command Palette (Ctrl+Shift+P)").clicked() {
                app.pending_command = Some(GuiCommand::OpenCommandPalette);
            }
            if ui.button("Settings... (Ctrl+,)").clicked() {
                app.pending_command = Some(GuiCommand::OpenSettings);
            }
            ui.add_space(8.0);
            ui.small("Tip: Press F11 for distraction-free Focus Mode.");
            ui.small("Tip: Virtual ports are saved per session and restored on reconnect.");
        });
    });

    if let Some(idx) = connect_session_idx {
        app.select_session(idx);
        if let Err(e) = app.connect() {
            app.toasts.error(format!("Connect failed: {e}"));
        }
    }
    if let Some(idx) = edit_session_idx {
        app.select_session(idx);
        let draft = app.config.sessions[idx].clone();
        app.dialog = Some(ActiveDialog::SessionEditor {
            draft,
            is_new: false,
        });
    }
    if let Some(idx) = delete_session_idx {
        app.delete_session(idx);
    }
    if let Some((path, stable)) = quick_connect_port {
        app.active_session_idx = None;
        app.adhoc_profile.port_path = path;
        app.adhoc_profile.stable_id = stable;
        if let Err(e) = app.connect() {
            app.toasts.error(format!("Connect failed: {e}"));
        }
    }
}

fn render_terminal_pane(ctx: &egui::Context, ui: &mut egui::Ui, app: &mut SerialBrokerApp) {
    let terminal_id = ui.make_persistent_id("serial_terminal_pane");
    let search_input_id = ui.make_persistent_id("terminal_search_input");
    let search_claiming_focus = app.terminal_search.open && app.terminal_search.focus_input;
    if search_claiming_focus {
        ctx.memory_mut(|m| m.request_focus(search_input_id));
    }
    let should_auto_focus = !search_claiming_focus
        && (app.focus_terminal_next_frame
            || (app.session.is_connected()
                && app.dialog.is_none()
                && !app.terminal_search.open
                && ctx.memory(|m| m.focused().is_none() && !m.any_popup_open())));
    if should_auto_focus {
        app.focus_terminal_next_frame = false;
        ctx.memory_mut(|m| m.request_focus(terminal_id));
    }
    let is_focused = !search_claiming_focus && ctx.memory(|m| m.has_focus(terminal_id));
    app.terminal_focused = is_focused;

    let profile = app.current_profile().clone();
    let tag_color = egui::Color32::from_rgb(
        profile.color_tag[0],
        profile.color_tag[1],
        profile.color_tag[2],
    );
    let border_color = if is_focused {
        tag_color
    } else {
        egui::Color32::from_rgb(48, 54, 61)
    };

    let font_size = clamp_terminal_font_size(app.config.ui.terminal_font_size);
    let font_id = egui::FontId::monospace(font_size);
    let (char_width, row_height) = ui.fonts(|f| {
        let sample = ['M', '0', 'a', '_'];
        let avg_w: f32 = sample
            .iter()
            .map(|&c| f.glyph_width(&font_id, c))
            .sum::<f32>()
            / sample.len() as f32;
        (avg_w.max(1.0), f.row_height(&font_id).max(font_size))
    });
    let total_logical_rows = app.session.terminal.line_count().max(1);
    let max_line_cols = app.session.terminal.max_row_len();
    let in_alt_screen = app.session.terminal.in_alt_screen();
    let effective_wrap = app.config.ui.terminal_wrap && !in_alt_screen;
    let line_ending: LineEnding = app.current_profile().line_ending.into();

    // Estimate visible viewport columns ahead of layout so visual soft-wrap fits cleanly
    // without clipping any trailing characters on the right edge.
    let scrollbar_reserve = ui.spacing().scroll.bar_width
        + ui.spacing().scroll.bar_inner_margin
        + ui.spacing().scroll.bar_outer_margin;
    let estimated_inner_w = (ui.available_width() - 16.0 - scrollbar_reserve - 4.0).max(char_width);
    let view_cols =
        ((estimated_inner_w / char_width).floor() as usize).clamp(MIN_TERM_COLS, MAX_TERM_COLS);

    // Compact terminal header bar (never overlaps UART text)
    ui.horizontal(|ui| {
        if is_focused {
            ui.colored_label(
                egui::Color32::from_rgb(56, 189, 248),
                "● Terminal Ready (type directly)",
            );
        } else {
            ui.label("Click terminal to type");
        }
        if !app.paste_queue.is_empty() {
            ui.colored_label(
                egui::Color32::from_rgb(235, 195, 65),
                format!("Pasting ({} left)...", app.paste_queue.len()),
            );
            if ui.small_button("Cancel Paste").clicked() {
                app.cancel_paste();
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Clear").clicked() {
                app.session.terminal.clear();
            }
            if ui
                .small_button("Find")
                .on_hover_text("Find in Terminal (Ctrl+F)")
                .clicked()
            {
                app.open_terminal_search();
            }
            if ui.small_button("Paste").clicked() {
                request_terminal_paste(app, ctx, terminal_id, line_ending);
            }
            if ui.small_button("Copy").clicked() {
                copy_terminal_to_clipboard(app, ctx, false);
            }
            ui.checkbox(&mut app.auto_scroll, "Auto-scroll");
            if ui
                .checkbox(&mut app.config.ui.terminal_wrap, "Wrap")
                .on_hover_text(
                    "Soft-wrap long lines to fit frame (Alt+Z). Uncheck for horizontal scrollbar (Shift+Wheel).",
                )
                .changed()
            {
                app.mark_config_dirty();
            }
            if ui
                .checkbox(&mut app.config.ui.show_tx_in_terminal, "TX")
                .on_hover_text("Annotate Send-bar and external client TX payloads in terminal")
                .changed()
            {
                app.mark_config_dirty();
            }
            let mut echo = app.current_profile().local_echo;
            if ui.checkbox(&mut echo, "Echo").changed() {
                app.current_profile_mut().local_echo = echo;
            }
            if max_line_cols > view_cols && !in_alt_screen {
                if effective_wrap {
                    ui.small(format!("Ln {total_logical_rows} · Max {max_line_cols}c"))
                        .on_hover_text("Long lines are soft-wrapped to fit viewport");
                } else {
                    ui.colored_label(
                        egui::Color32::from_rgb(235, 195, 65),
                        format!("↔ Max {max_line_cols}c"),
                    )
                    .on_hover_text(
                        "Lines exceed frame width — use bottom scrollbar, Shift+Wheel, or enable Wrap (Alt+Z)",
                    );
                }
            } else {
                ui.small(format!("Ln {total_logical_rows}"));
            }
        });
    });

    if app.terminal_search.open {
        render_terminal_search_bar(ctx, ui, app, search_input_id, terminal_id);
        app.sync_terminal_search(true);
    }

    let visual_rows = app
        .session
        .terminal
        .build_visual_rows(view_cols, effective_wrap, is_focused);
    let total_visual_rows = visual_rows.len().max(1);
    let has_horizontal_overflow = !effective_wrap && max_line_cols > view_cols;
    let search_highlight = if app.terminal_search.open && !app.terminal_search.matches.is_empty() {
        Some(SearchHighlight {
            matches: &app.terminal_search.matches,
            active_match: app.terminal_search.current_match,
        })
    } else {
        None
    };

    let mut first_row_top = ui.cursor().top();
    let mut content_left = ui.cursor().left();
    let mut visible_start = 0usize;

    let scroll_out = egui::Frame::NONE
        .fill(TERMINAL_BG)
        .stroke(egui::Stroke::new(1.5_f32, border_color))
        .corner_radius(4.0)
        .inner_margin(8.0)
        .show(ui, |ui| {
            // Set item_spacing.y = 0.0 BEFORE `show_rows` so ScrollArea computes the
            // virtual scroll height with `row_height + 0.0` instead of `row_height + 3.0`
            // (which otherwise leaves ~3px * visible_rows of empty black gap at the bottom).
            ui.spacing_mut().item_spacing.y = 0.0;
            let scroll = if effective_wrap {
                egui::ScrollArea::vertical()
            } else {
                egui::ScrollArea::both()
            };
            scroll
                .id_salt("terminal_scroll")
                .auto_shrink([false, false])
                // Disable drag-to-scroll so mouse drags select text cleanly.
                .drag_to_scroll(false)
                // Pause auto-scroll while actively dragging a text selection.
                .stick_to_bottom(app.auto_scroll && app.drag_anchor.is_none())
                .show_rows(ui, row_height, total_visual_rows, |ui, row_range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if !effective_wrap {
                        let min_w = ((max_line_cols.max(view_cols) + 2) as f32) * char_width;
                        ui.set_min_width(min_w);
                    }
                    visible_start = row_range.start;
                    first_row_top = ui.cursor().top();
                    content_left = ui.cursor().left();
                    for vis_idx in row_range {
                        let slice = visual_rows[vis_idx];
                        let job = app
                            .session
                            .terminal
                            .build_visual_row_layout_job_with_search(
                                slice,
                                &font_id,
                                is_focused,
                                search_highlight,
                            );
                        ui.add(
                            egui::Label::new(job)
                                .selectable(false)
                                .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    }
                })
        })
        .inner;

    if app.terminal_search.scroll_to_active {
        app.terminal_search.scroll_to_active = false;
        if let Some(active) = app.terminal_search.active_match() {
            let target_vis_idx = visual_rows
                .iter()
                .position(|s| {
                    s.logical_row == active.row
                        && active.col_start >= s.col_start
                        && active.col_start < s.col_end
                })
                .or_else(|| visual_rows.iter().position(|s| s.logical_row == active.row));
            if let Some(vis_idx) = target_vis_idx {
                let viewport_h = scroll_out.inner_rect.height();
                let max_offset_y = (scroll_out.content_size.y - viewport_h).max(0.0);
                let match_y = vis_idx as f32 * row_height;
                let mut state = scroll_out.state;
                state.offset.y = (match_y - viewport_h * 0.4).clamp(0.0, max_offset_y);
                if !effective_wrap {
                    let viewport_w = scroll_out.inner_rect.width();
                    let max_offset_x = (scroll_out.content_size.x - viewport_w).max(0.0);
                    let match_x = active.col_start as f32 * char_width;
                    let match_end_x = active.col_end as f32 * char_width;
                    if match_x < state.offset.x || match_end_x > state.offset.x + viewport_w {
                        state.offset.x = (match_x - viewport_w * 0.25).clamp(0.0, max_offset_x);
                    }
                }
                state.store(ctx, scroll_out.id);
                ctx.request_repaint();
            }
        }
    }

    // Exclude the scrollbar gutters so clicks/drags on scrollbars are not swallowed.
    let mut term_rect = scroll_out.inner_rect;
    if term_rect.width() > scrollbar_reserve + 16.0 {
        term_rect.max.x -= scrollbar_reserve;
    }
    if has_horizontal_overflow && term_rect.height() > scrollbar_reserve + 16.0 {
        term_rect.max.y -= scrollbar_reserve;
    }

    // Keep the 2D VT100 screen grid synchronized with the visible terminal pane dimensions.
    if term_rect.width() > char_width * (MIN_TERM_COLS as f32)
        && term_rect.height() > row_height * (MIN_TERM_ROWS as f32)
    {
        let fit_cols =
            ((term_rect.width() / char_width).floor() as usize).clamp(MIN_TERM_COLS, MAX_TERM_COLS);
        let fit_rows = ((term_rect.height() / row_height).floor() as usize)
            .clamp(MIN_TERM_ROWS, MAX_TERM_ROWS);
        if (fit_rows, fit_cols) != app.session.terminal.size() {
            app.session.terminal.resize(fit_rows, fit_cols);
            ctx.request_repaint();
        }
    }

    let pos_to_term = |p: egui::Pos2, term: &TerminalBuffer| -> TermPos {
        let rel_row = ((p.y - first_row_top) / row_height).floor() as isize;
        let vis_idx =
            (visible_start as isize + rel_row).clamp(0, (total_visual_rows - 1) as isize) as usize;
        let slice = visual_rows[vis_idx];
        let raw_vis_col = ((p.x - content_left).max(0.0) / char_width).round() as usize;
        let slice_len = slice.col_end.saturating_sub(slice.col_start);
        let vis_col = if effective_wrap {
            raw_vis_col.min(slice_len)
        } else {
            raw_vis_col
        };
        TermPos {
            row: slice.logical_row,
            col: (slice.col_start + vis_col).min(term.row_len(slice.logical_row)),
        }
    };

    let mods = ctx.input(|i| i.modifiers);

    let term_interact = ui.interact(term_rect, terminal_id, egui::Sense::click_and_drag());
    if term_interact.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::Text);
        // Ctrl + ScrollWheel zooms terminal font size smoothly.
        let zoom_delta = ctx.input(|i| {
            if i.modifiers.ctrl || i.modifiers.command {
                i.raw_scroll_delta.y
            } else {
                0.0
            }
        });
        if zoom_delta.abs() > f32::EPSILON {
            let step = if zoom_delta > 0.0 { 1.0 } else { -1.0 };
            let next = clamp_terminal_font_size(app.config.ui.terminal_font_size + step);
            if (next - app.config.ui.terminal_font_size).abs() > f32::EPSILON {
                app.config.ui.terminal_font_size = next;
                app.mark_config_dirty();
            }
        }
    }

    if term_interact.triple_clicked_by(egui::PointerButton::Primary) {
        if let Some(ptr) = term_interact.interact_pointer_pos() {
            let p = pos_to_term(ptr, &app.session.terminal);
            app.session.terminal.select_line(p.row);
            app.drag_anchor = None;
            app.selection_anchor = Some(TermPos { row: p.row, col: 0 });
            if let Some(sel) = app.session.terminal.selected_text() {
                app.sync_primary_selection(&sel);
            }
            ctx.memory_mut(|m| m.request_focus(terminal_id));
            app.terminal_focused = true;
        }
    } else if term_interact.double_clicked_by(egui::PointerButton::Primary) {
        if let Some(ptr) = term_interact.interact_pointer_pos() {
            let p = pos_to_term(ptr, &app.session.terminal);
            app.session.terminal.select_word_at(p);
            app.drag_anchor = None;
            app.selection_anchor = Some(p);
            if let Some(sel) = app.session.terminal.selected_text() {
                app.sync_primary_selection(&sel);
            }
            ctx.memory_mut(|m| m.request_focus(terminal_id));
            app.terminal_focused = true;
        }
    } else if term_interact.drag_started_by(egui::PointerButton::Primary) {
        let origin = ctx
            .input(|i| i.pointer.press_origin())
            .or_else(|| term_interact.interact_pointer_pos());
        if let Some(start_ptr) = origin {
            let anchor = pos_to_term(start_ptr, &app.session.terminal);
            let head = term_interact
                .interact_pointer_pos()
                .map(|p| pos_to_term(p, &app.session.terminal))
                .unwrap_or(anchor);
            app.drag_anchor = Some(anchor);
            app.selection_anchor = Some(anchor);
            app.session.terminal.set_selection(anchor, head);
            ctx.memory_mut(|m| m.request_focus(terminal_id));
            app.terminal_focused = true;
        }
    } else if term_interact.dragged_by(egui::PointerButton::Primary) {
        let ptr = term_interact
            .interact_pointer_pos()
            .or_else(|| ctx.input(|i| i.pointer.hover_pos()));
        if let (Some(anchor), Some(ptr)) = (app.drag_anchor, ptr) {
            let head = pos_to_term(ptr, &app.session.terminal);
            app.session.terminal.set_selection(anchor, head);

            // Auto-scroll when dragging outside the visible terminal pane
            // so users can easily select across many lines or long unwrapped lines.
            let scroll_step_y = if ptr.y < term_rect.top() {
                -((term_rect.top() - ptr.y).min(48.0) * 0.5).max(row_height * 0.5)
            } else if ptr.y > term_rect.bottom() {
                ((ptr.y - term_rect.bottom()).min(48.0) * 0.5).max(row_height * 0.5)
            } else {
                0.0
            };
            let scroll_step_x = if !effective_wrap {
                if ptr.x < term_rect.left() {
                    -((term_rect.left() - ptr.x).min(64.0) * 0.5).max(char_width * 2.0)
                } else if ptr.x > term_rect.right() {
                    ((ptr.x - term_rect.right()).min(64.0) * 0.5).max(char_width * 2.0)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            if scroll_step_y.abs() > f32::EPSILON || scroll_step_x.abs() > f32::EPSILON {
                let max_offset_y =
                    (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                let max_offset_x =
                    (scroll_out.content_size.x - scroll_out.inner_rect.width()).max(0.0);
                let mut state = scroll_out.state;
                state.offset.y = (state.offset.y + scroll_step_y).clamp(0.0, max_offset_y);
                state.offset.x = (state.offset.x + scroll_step_x).clamp(0.0, max_offset_x);
                state.store(ctx, scroll_out.id);
                ctx.request_repaint();
            }
        }
    } else if term_interact.clicked_by(egui::PointerButton::Primary) {
        if let Some(ptr) = term_interact.interact_pointer_pos() {
            let p = pos_to_term(ptr, &app.session.terminal);
            if mods.shift {
                if let Some(anchor) = app.selection_anchor {
                    app.session.terminal.set_selection(anchor, p);
                    if let Some(sel) = app.session.terminal.selected_text() {
                        app.sync_primary_selection(&sel);
                    }
                } else {
                    app.selection_anchor = Some(p);
                }
            } else {
                app.session.terminal.clear_selection();
                app.selection_anchor = Some(p);
            }
        } else {
            app.session.terminal.clear_selection();
        }
        ctx.memory_mut(|m| m.request_focus(terminal_id));
        app.terminal_focused = true;
    }

    if term_interact.drag_stopped() {
        app.drag_anchor = None;
        if let Some(sel) = app.session.terminal.selected_text() {
            app.sync_primary_selection(&sel);
        }
    }

    // Middle mouse button (scroll-wheel click): paste immediately on press
    // so slight wheel jitter never cancels the click.
    let middle_pressed_in_term = ctx.input(|i| {
        i.pointer.button_pressed(egui::PointerButton::Middle)
            && i.pointer
                .interact_pos()
                .or_else(|| i.pointer.hover_pos())
                .is_some_and(|p| term_rect.contains(p))
    });
    if middle_pressed_in_term {
        paste_middle_click(app, ctx, terminal_id, line_ending);
    }

    term_interact.context_menu(|ui| {
        let has_sel = app.session.terminal.has_selection();
        if ui
            .add_enabled(has_sel, egui::Button::new("Copy (Ctrl+Shift+C)"))
            .clicked()
        {
            copy_terminal_to_clipboard(app, ctx, false);
            ui.close_menu();
        }
        if ui.button("Paste (Ctrl+V / Middle-Click)").clicked() {
            request_terminal_paste(app, ctx, terminal_id, line_ending);
            ui.close_menu();
        }
        if ui.button("Select All (Ctrl+Shift+A)").clicked() {
            app.session.terminal.select_all();
            if let Some(sel) = app.session.terminal.selected_text() {
                app.sync_primary_selection(&sel);
            }
            ui.close_menu();
        }
        if ui.button("Copy All").clicked() {
            copy_terminal_to_clipboard(app, ctx, true);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Find... (Ctrl+F)").clicked() {
            app.pending_command = Some(GuiCommand::FindInTerminal);
            ui.close_menu();
        }
        ui.separator();
        if ui
            .button(if app.config.ui.terminal_wrap {
                "Disable Line Wrap (Horizontal Scroll)  (Alt+Z)"
            } else {
                "Enable Line Wrap  (Alt+Z)"
            })
            .clicked()
        {
            app.pending_command = Some(GuiCommand::ToggleLineWrap);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Zoom In (Ctrl+=)").clicked() {
            app.pending_command = Some(GuiCommand::ZoomIn);
            ui.close_menu();
        }
        if ui.button("Zoom Out (Ctrl+-)").clicked() {
            app.pending_command = Some(GuiCommand::ZoomOut);
            ui.close_menu();
        }
        if ui.button("Reset Font Size (Ctrl+0)").clicked() {
            app.pending_command = Some(GuiCommand::ResetZoom);
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Clear Terminal").clicked() {
            app.session.terminal.clear();
            ui.close_menu();
        }
    });

    let events = ctx.input(|i| i.events.clone());
    let mut paste_consumed = false;

    if app.pending_paste {
        for ev in &events {
            if let egui::Event::Paste(text) = ev {
                app.pending_paste = false;
                paste_consumed = true;
                app.enqueue_paste(text, line_ending);
                break;
            }
        }
    }

    if app.terminal_focused {
        ctx.memory_mut(|m| {
            m.set_focus_lock_filter(
                terminal_id,
                egui::EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            );
        });
        for ev in &events {
            if paste_consumed && matches!(ev, egui::Event::Paste(_)) {
                continue;
            }
            let app_cursor = app.session.terminal.application_cursor_keys();
            match encode_terminal_event_with_mode(ev, mods, line_ending, app_cursor) {
                TerminalInputAction::SendBytes(bytes) => {
                    // Pressing Ctrl+C (0x03) also aborts any in-flight multi-line paste.
                    if bytes == [0x03] && !app.paste_queue.is_empty() {
                        app.cancel_paste();
                    }
                    if let Err(e) = app.send_raw_bytes(&bytes) {
                        app.toasts.warn(format!("Not connected: {e}"));
                    }
                }
                TerminalInputAction::PasteText(text) => {
                    app.enqueue_paste(&text, line_ending);
                }
                TerminalInputAction::CopyToClipboard => {
                    copy_terminal_to_clipboard(app, ctx, false);
                }
                TerminalInputAction::RequestPaste => {
                    request_terminal_paste(app, ctx, terminal_id, line_ending);
                }
                TerminalInputAction::SelectAll => {
                    app.session.terminal.select_all();
                    if let Some(sel) = app.session.terminal.selected_text() {
                        app.sync_primary_selection(&sel);
                    }
                }
                TerminalInputAction::None => {}
            }
        }
    }
}

fn copy_terminal_to_clipboard(app: &mut SerialBrokerApp, ctx: &egui::Context, force_all: bool) {
    if !force_all {
        if let Some(selected) = app.session.terminal.selected_text() {
            ctx.copy_text(selected);
            app.toasts.info("Copied selection to clipboard");
            return;
        }
    }
    ctx.copy_text(app.session.terminal.plain_text());
    app.toasts.info("Copied terminal output to clipboard");
}

fn request_terminal_paste(
    app: &mut SerialBrokerApp,
    ctx: &egui::Context,
    terminal_id: egui::Id,
    line_ending: LineEnding,
) {
    ctx.memory_mut(|m| m.request_focus(terminal_id));
    app.terminal_focused = true;
    if let Some(text) = app.read_clipboard_paste() {
        app.enqueue_paste(&text, line_ending);
    } else {
        app.pending_paste = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }
}

fn paste_middle_click(
    app: &mut SerialBrokerApp,
    ctx: &egui::Context,
    terminal_id: egui::Id,
    line_ending: LineEnding,
) {
    ctx.memory_mut(|m| m.request_focus(terminal_id));
    app.terminal_focused = true;
    if let Some(text) = app.read_middle_click_paste() {
        app.enqueue_paste(&text, line_ending);
    } else {
        request_terminal_paste(app, ctx, terminal_id, line_ending);
    }
}

fn render_terminal_search_bar(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    app: &mut SerialBrokerApp,
    search_input_id: egui::Id,
    terminal_id: egui::Id,
) {
    let mut nav_delta: i8 = 0;
    let mut close_search = false;
    let mut keep_search_focus = false;

    egui::Frame::NONE
        .fill(egui::Color32::from_rgb(22, 27, 34))
        .stroke(egui::Stroke::new(
            1.0_f32,
            egui::Color32::from_rgb(48, 54, 61),
        ))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Find:");

                let resp = ui.add(
                    egui::TextEdit::singleline(&mut app.terminal_search.query)
                        .id(search_input_id)
                        .hint_text("Search terminal...")
                        .desired_width(240.0),
                );

                if app.terminal_search.focus_input {
                    app.terminal_search.focus_input = false;
                    resp.request_focus();
                }
                if app.terminal_search.select_all_input {
                    app.terminal_search.select_all_input = false;
                    if !app.terminal_search.query.is_empty() {
                        if let Some(mut state) = egui::TextEdit::load_state(ctx, search_input_id) {
                            let char_len = app.terminal_search.query.chars().count();
                            state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::two(
                                    egui::text::CCursor::new(0),
                                    egui::text::CCursor::new(char_len),
                                )));
                            state.store(ctx, search_input_id);
                        }
                    }
                }

                // Sync right after edit so match counter reflects latest query on this frame.
                app.sync_terminal_search(true);

                if resp.has_focus() || resp.lost_focus() {
                    let (enter, shift, esc) = ctx.input(|i| {
                        (
                            i.key_pressed(egui::Key::Enter),
                            i.modifiers.shift,
                            i.key_pressed(egui::Key::Escape),
                        )
                    });
                    if esc {
                        close_search = true;
                    } else if enter {
                        nav_delta = if shift { -1 } else { 1 };
                        keep_search_focus = true;
                    }
                }

                if ui
                    .selectable_label(app.terminal_search.case_sensitive, "Aa")
                    .on_hover_text("Match Case")
                    .clicked()
                {
                    app.terminal_search.case_sensitive = !app.terminal_search.case_sensitive;
                    app.sync_terminal_search(true);
                    keep_search_focus = true;
                }

                let total = app.terminal_search.matches.len();
                let has_matches = total > 0;
                if app.terminal_search.query.is_empty() {
                    ui.colored_label(egui::Color32::from_rgb(139, 148, 158), "Type to search");
                } else if has_matches {
                    let cur = app.terminal_search.current_match.map_or(0, |i| i + 1);
                    ui.label(format!("{cur} / {total}"));
                } else {
                    ui.colored_label(egui::Color32::from_rgb(248, 81, 73), "No matches");
                }

                if ui
                    .add_enabled(has_matches, egui::Button::new("▲").small())
                    .on_hover_text("Previous match (Shift+Enter / Shift+F3)")
                    .clicked()
                {
                    nav_delta = -1;
                }
                if ui
                    .add_enabled(has_matches, egui::Button::new("▼").small())
                    .on_hover_text("Next match (Enter / F3)")
                    .clicked()
                {
                    nav_delta = 1;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("×")
                        .on_hover_text("Close search (Esc)")
                        .clicked()
                    {
                        close_search = true;
                    }
                });
            });
        });
    ui.add_space(4.0);

    if close_search {
        app.close_terminal_search();
        ctx.memory_mut(|m| m.request_focus(terminal_id));
    } else {
        if nav_delta > 0 {
            app.terminal_search_next();
        } else if nav_delta < 0 {
            app.terminal_search_prev();
        }
        if keep_search_focus {
            ctx.memory_mut(|m| m.request_focus(search_input_id));
        }
    }
}
