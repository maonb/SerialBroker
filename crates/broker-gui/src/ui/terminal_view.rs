//! Central workspace: Welcome view (when disconnected & empty) and VT100 Terminal pane.

use crate::app::{ActiveDialog, SerialBrokerApp};
use crate::commands::GuiCommand;
use crate::config::clamp_terminal_font_size;
use crate::terminal::{
    encode_terminal_event_with_mode, LineEnding, SearchHighlight, SelectionGranularity, TermPos,
    TerminalBuffer, TerminalInputAction, TrailingSelectionFill, VisualRowSlice, MAX_TERM_COLS,
    MAX_TERM_ROWS, MIN_TERM_COLS, MIN_TERM_ROWS, SELECTION_BG, TERMINAL_BG, TERMINAL_FG,
};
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
                        let lock_pid = sess
                            .stable_id
                            .as_deref()
                            .filter(|_| sess.prefer_stable_id)
                            .and_then(|st| app.cached_lock_holder_pid(st))
                            .or_else(|| app.cached_lock_holder_pid(&sess.port_path));
                        if let Some(pid) = lock_pid {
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

    let ppp = ctx.pixels_per_point().max(0.5);
    let font_size = clamp_terminal_font_size(app.config.ui.terminal_font_size);
    let font_id = egui::FontId::monospace(font_size);
    let (cell_width, row_height) = ui.fonts(|f| {
        // Match `epaint::text_layout::layout_section`, which rounds `cursor_x` to the pixel grid
        // after every glyph. Using the pixel-rounded advance eliminates cumulative horizontal drift.
        let raw_w = f.glyph_width(&font_id, '0').max(1.0);
        let rounded_w = ((raw_w * ppp).round() / ppp).max(1.0);
        let raw_h = f.row_height(&font_id).max(font_size);
        let rounded_h = ((raw_h * ppp).round() / ppp).max(1.0);
        (rounded_w, rounded_h)
    });
    let total_logical_rows = app.session.terminal.line_count().max(1);
    let max_line_cols = app.session.terminal.max_row_len_cached();
    let in_alt_screen = app.session.terminal.in_alt_screen();
    let effective_wrap = app.config.ui.terminal_wrap && !in_alt_screen;
    let line_ending: LineEnding = app.current_profile().line_ending.into();

    // Use the exact measured inner terminal width when outer width hasn't changed,
    // falling back to a conservative scrollbar-safe estimate on the first frame / resize.
    let outer_avail_w = ui.available_width();
    let scrollbar_reserve = ui.spacing().scroll.bar_width
        + ui.spacing().scroll.bar_inner_margin
        + ui.spacing().scroll.bar_outer_margin;
    let estimated_inner_w = match app.pointer_state.last_layout_widths {
        Some((prev_outer, prev_inner)) if (prev_outer - outer_avail_w).abs() <= 1.5 => {
            prev_inner.max(cell_width)
        }
        _ => (outer_avail_w - 19.0 - scrollbar_reserve).max(cell_width),
    };
    let view_cols =
        ((estimated_inner_w / cell_width).floor() as usize).clamp(MIN_TERM_COLS, MAX_TERM_COLS);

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

    // O(1) cached Arc<[VisualRowSlice]> when terminal content and viewport layout are unchanged.
    let visual_rows =
        app.session
            .terminal
            .visual_rows_cached(view_cols, effective_wrap, is_focused);
    let total_visual_rows = visual_rows.len().max(1);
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
    let mut rendered_rows: Vec<RenderedVisualRow> = Vec::new();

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
                // Pause auto-scroll immediately while the mouse button is pressed for selection.
                .stick_to_bottom(app.auto_scroll && !app.pointer_state.active_drag)
                .show_rows(ui, row_height, total_visual_rows, |ui, row_range| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let min_row_w = if !effective_wrap {
                        ((max_line_cols.max(view_cols) + 2) as f32) * cell_width
                    } else {
                        ui.available_width().max(cell_width)
                    };
                    if !effective_wrap {
                        ui.set_min_width(min_row_w);
                    }
                    visible_start = row_range.start;
                    first_row_top = ui.cursor().top();
                    content_left = ui.cursor().left();
                    rendered_rows.reserve(row_range.len());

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
                        let galley = ui.fonts(|f| f.layout_job(job));
                        let alloc_w = ui.available_width().max(galley.size().x).max(min_row_w);
                        let (_, row_rect) = ui.allocate_space(egui::vec2(alloc_w, row_height));

                        if ui.is_rect_visible(row_rect) {
                            let trailing_fill = app
                                .session
                                .terminal
                                .slice_trailing_selection_fill(slice, is_focused);
                            let text_right_x = row_rect.left() + galley.rect.right().max(0.0);
                            match trailing_fill {
                                TrailingSelectionFill::None => {}
                                TrailingSelectionFill::NewlineCell => {
                                    let fill_rect = egui::Rect::from_min_max(
                                        egui::pos2(text_right_x, row_rect.top()),
                                        egui::pos2(
                                            (text_right_x + cell_width).min(row_rect.right()),
                                            row_rect.bottom(),
                                        ),
                                    );
                                    if fill_rect.width() > 0.0 {
                                        ui.painter().rect_filled(fill_rect, 0.0, SELECTION_BG);
                                    }
                                }
                                TrailingSelectionFill::FullRow => {
                                    let fill_rect = egui::Rect::from_min_max(
                                        egui::pos2(text_right_x, row_rect.top()),
                                        egui::pos2(row_rect.right(), row_rect.bottom()),
                                    );
                                    if fill_rect.width() > 0.0 {
                                        ui.painter().rect_filled(fill_rect, 0.0, SELECTION_BG);
                                    }
                                }
                            }

                            if !galley.is_empty() {
                                let y_offset = ((row_height - galley.size().y) * 0.5).max(0.0);
                                let galley_pos =
                                    egui::pos2(row_rect.left(), row_rect.top() + y_offset);
                                ui.painter().galley(galley_pos, galley.clone(), TERMINAL_FG);
                            }
                        }

                        rendered_rows.push(RenderedVisualRow {
                            vis_idx,
                            slice,
                            rect: row_rect,
                            galley,
                        });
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
                    let match_x = active.col_start as f32 * cell_width;
                    let match_end_x = active.col_end as f32 * cell_width;
                    if match_x < state.offset.x || match_end_x > state.offset.x + viewport_w {
                        state.offset.x = (match_x - viewport_w * 0.25).clamp(0.0, max_offset_x);
                    }
                }
                state.store(ctx, scroll_out.id);
                ctx.request_repaint();
            }
        }
    }

    // `scroll_out.inner_rect` already excludes non-floating scrollbars in egui;
    // only reserve the thin overlay strip when floating scrollbars are active and overflowing.
    let floating_bars = ui.spacing().scroll.floating;
    let floating_bar_thickness =
        ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_outer_margin;
    let has_v_scroll = scroll_out.content_size.y > scroll_out.inner_rect.height() + 0.5;
    let has_h_scroll =
        !effective_wrap && scroll_out.content_size.x > scroll_out.inner_rect.width() + 0.5;
    let mut term_rect = scroll_out.inner_rect;
    if floating_bars {
        if has_v_scroll && term_rect.width() > floating_bar_thickness + 16.0 {
            term_rect.max.x -= floating_bar_thickness;
        }
        if has_h_scroll && term_rect.height() > floating_bar_thickness + 16.0 {
            term_rect.max.y -= floating_bar_thickness;
        }
    }
    app.pointer_state.last_layout_widths = Some((outer_avail_w, term_rect.width()));
    app.pointer_state.last_first_row_rect = rendered_rows.first().map(|r| r.rect);

    app.pointer_state
        .sync_evictions(app.session.terminal.evicted_lines());

    let hit_ctx = TerminalHitContext {
        rendered_rows: &rendered_rows,
        visual_rows: &visual_rows,
        visible_start,
        first_row_top,
        content_left,
        cell_width,
        row_height,
        effective_wrap,
    };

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

    let was_popup_open = term_interact.context_menu_opened() || ctx.memory(|m| m.any_popup_open());

    // Middle mouse button (scroll-wheel click): paste immediately on press
    // so slight wheel jitter never cancels the click.
    let middle_pressed_in_term = !was_popup_open
        && ctx.input(|i| {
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

    let mods = ctx.input(|i| i.modifiers);
    handle_terminal_pointer_selection(
        ctx,
        app,
        terminal_id,
        term_rect,
        &term_interact,
        was_popup_open,
        &scroll_out,
        &hit_ctx,
    );

    // Keep the 2D VT100 screen grid synchronized with the visible terminal pane dimensions
    // (after pointer hit-testing so `rendered_rows` indices match `terminal` 1:1 on resize frames).
    if term_rect.width() > cell_width * (MIN_TERM_COLS as f32)
        && term_rect.height() > row_height * (MIN_TERM_ROWS as f32)
    {
        let fit_cols =
            ((term_rect.width() / cell_width).floor() as usize).clamp(MIN_TERM_COLS, MAX_TERM_COLS);
        let fit_rows = ((term_rect.height() / row_height).floor() as usize)
            .clamp(MIN_TERM_ROWS, MAX_TERM_ROWS);
        if (fit_rows, fit_cols) != app.session.terminal.size() {
            app.session.terminal.resize(fit_rows, fit_cols);
            ctx.request_repaint();
        }
    }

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

/// Maximum interval (seconds) between consecutive primary presses for double/triple-click.
const MULTI_CLICK_MAX_INTERVAL_SEC: f64 = 0.45;

/// Maximum pointer distance (points) between consecutive presses for double/triple-click.
const MULTI_CLICK_MAX_DIST: f32 = 8.0;

struct RenderedVisualRow {
    vis_idx: usize,
    slice: VisualRowSlice,
    rect: egui::Rect,
    galley: std::sync::Arc<egui::Galley>,
}

struct CellHit {
    pos: TermPos,
    drag_pos: TermPos,
    in_text: bool,
    in_row_y: bool,
}

struct TerminalHitContext<'a> {
    rendered_rows: &'a [RenderedVisualRow],
    visual_rows: &'a [VisualRowSlice],
    visible_start: usize,
    first_row_top: f32,
    content_left: f32,
    cell_width: f32,
    row_height: f32,
    effective_wrap: bool,
}

impl<'a> TerminalHitContext<'a> {
    /// Map screen pointer position `p` to an exact character boundary (`0..=row_len`)
    /// using the laid-out `Galley` glyph midpoints for visible rows.
    fn hit_test_caret(&self, p: egui::Pos2, term: &TerminalBuffer) -> TermPos {
        let total_visual_rows = self.visual_rows.len();
        if total_visual_rows == 0 {
            return TermPos { row: 0, col: 0 };
        }

        if let (Some(first), Some(last)) = (self.rendered_rows.first(), self.rendered_rows.last()) {
            if p.y < first.rect.top() {
                if first.vis_idx == 0 {
                    return TermPos {
                        row: self.visual_rows[0].logical_row,
                        col: 0,
                    };
                }
                let rows_above =
                    (((first.rect.top() - p.y) / self.row_height).ceil() as usize).max(1);
                let vis_idx = first.vis_idx.saturating_sub(rows_above);
                return self.fallback_caret_in_slice(self.visual_rows[vis_idx], p.x, term);
            }

            if p.y >= last.rect.bottom() {
                let rows_below =
                    (((p.y - last.rect.bottom()) / self.row_height).floor() as usize) + 1;
                let raw_vis_idx = last.vis_idx + rows_below;
                if raw_vis_idx >= total_visual_rows {
                    let last_slice = self.visual_rows[total_visual_rows - 1];
                    return TermPos {
                        row: last_slice.logical_row,
                        col: term.row_len(last_slice.logical_row),
                    };
                }
                return self.fallback_caret_in_slice(self.visual_rows[raw_vis_idx], p.x, term);
            }

            let idx = self
                .rendered_rows
                .partition_point(|r| r.rect.bottom() <= p.y)
                .min(self.rendered_rows.len() - 1);
            let r = &self.rendered_rows[idx];
            let row_len = term.row_len(r.slice.logical_row);
            let slice_len = r.slice.col_end.saturating_sub(r.slice.col_start);
            let local_x = p.x - r.rect.left();
            if local_x <= 0.0 {
                return TermPos {
                    row: r.slice.logical_row,
                    col: r.slice.col_start.min(row_len),
                };
            }
            if let Some(g_row) = r.galley.rows.first() {
                if !g_row.glyphs.is_empty() {
                    let g_col = g_row.char_at(local_x);
                    let vis_col = if self.effective_wrap {
                        g_col.min(slice_len)
                    } else {
                        g_col
                    };
                    return TermPos {
                        row: r.slice.logical_row,
                        col: (r.slice.col_start + vis_col).min(row_len),
                    };
                }
            }
            return TermPos {
                row: r.slice.logical_row,
                col: r.slice.col_start.min(row_len),
            };
        }

        let rel_row = ((p.y - self.first_row_top) / self.row_height).floor() as isize;
        let vis_idx = (self.visible_start as isize + rel_row)
            .clamp(0, (total_visual_rows - 1) as isize) as usize;
        self.fallback_caret_in_slice(self.visual_rows[vis_idx], p.x, term)
    }

    /// Map screen pointer position `p` to the character cell whose bounding box contains `p`
    /// (used for double-click word/cluster selection and triple-click line selection).
    fn hit_test_cell(&self, p: egui::Pos2, term: &TerminalBuffer) -> CellHit {
        let total_visual_rows = self.visual_rows.len();
        if total_visual_rows == 0 {
            return CellHit {
                pos: TermPos { row: 0, col: 0 },
                drag_pos: TermPos { row: 0, col: 0 },
                in_text: false,
                in_row_y: false,
            };
        }

        if let (Some(first), Some(last)) = (self.rendered_rows.first(), self.rendered_rows.last()) {
            if p.y < first.rect.top() {
                if first.vis_idx == 0 {
                    let row0 = self.visual_rows[0].logical_row;
                    return CellHit {
                        pos: TermPos { row: row0, col: 0 },
                        drag_pos: TermPos { row: row0, col: 0 },
                        in_text: false,
                        in_row_y: false,
                    };
                }
                let rows_above =
                    (((first.rect.top() - p.y) / self.row_height).ceil() as usize).max(1);
                let vis_idx = first.vis_idx.saturating_sub(rows_above);
                return self.fallback_cell_in_slice(self.visual_rows[vis_idx], p.x, term, true);
            }

            if p.y >= last.rect.bottom() {
                let rows_below =
                    (((p.y - last.rect.bottom()) / self.row_height).floor() as usize) + 1;
                let raw_vis_idx = last.vis_idx + rows_below;
                if raw_vis_idx >= total_visual_rows {
                    let last_row = self.visual_rows[total_visual_rows - 1].logical_row;
                    let end_col = term.row_len(last_row);
                    return CellHit {
                        pos: TermPos {
                            row: last_row,
                            col: end_col.saturating_sub(1),
                        },
                        drag_pos: TermPos {
                            row: last_row,
                            col: end_col,
                        },
                        in_text: false,
                        in_row_y: false,
                    };
                }
                return self.fallback_cell_in_slice(self.visual_rows[raw_vis_idx], p.x, term, true);
            }

            let idx = self
                .rendered_rows
                .partition_point(|r| r.rect.bottom() <= p.y)
                .min(self.rendered_rows.len() - 1);
            let r = &self.rendered_rows[idx];
            let logical_row = r.slice.logical_row;
            let row_len = term.row_len(logical_row);
            let local_x = p.x - r.rect.left();

            if row_len == 0 {
                return CellHit {
                    pos: TermPos {
                        row: logical_row,
                        col: 0,
                    },
                    drag_pos: TermPos {
                        row: logical_row,
                        col: 0,
                    },
                    in_text: false,
                    in_row_y: true,
                };
            }
            if local_x < 0.0 {
                return CellHit {
                    pos: TermPos {
                        row: logical_row,
                        col: r.slice.col_start.min(row_len - 1),
                    },
                    drag_pos: TermPos {
                        row: logical_row,
                        col: r.slice.col_start.min(row_len),
                    },
                    in_text: false,
                    in_row_y: true,
                };
            }
            if let Some(g_row) = r.galley.rows.first() {
                for (i, glyph) in g_row.glyphs.iter().enumerate() {
                    if local_x < glyph.max_x() {
                        let col = r.slice.col_start + i;
                        if col < row_len {
                            return CellHit {
                                pos: TermPos {
                                    row: logical_row,
                                    col,
                                },
                                drag_pos: TermPos {
                                    row: logical_row,
                                    col,
                                },
                                in_text: true,
                                in_row_y: true,
                            };
                        }
                        break;
                    }
                }
            }

            let slice_text_end = r.slice.col_end.min(row_len);
            return CellHit {
                pos: TermPos {
                    row: logical_row,
                    col: slice_text_end.saturating_sub(1),
                },
                drag_pos: TermPos {
                    row: logical_row,
                    col: slice_text_end,
                },
                in_text: false,
                in_row_y: true,
            };
        }

        let rel_row = ((p.y - self.first_row_top) / self.row_height).floor() as isize;
        let vis_idx = (self.visible_start as isize + rel_row)
            .clamp(0, (total_visual_rows - 1) as isize) as usize;
        self.fallback_cell_in_slice(self.visual_rows[vis_idx], p.x, term, true)
    }

    fn fallback_caret_in_slice(
        &self,
        slice: VisualRowSlice,
        x: f32,
        term: &TerminalBuffer,
    ) -> TermPos {
        let raw_vis_col = ((x - self.content_left).max(0.0) / self.cell_width).round() as usize;
        let slice_len = slice.col_end.saturating_sub(slice.col_start);
        let vis_col = if self.effective_wrap {
            raw_vis_col.min(slice_len)
        } else {
            raw_vis_col
        };
        TermPos {
            row: slice.logical_row,
            col: (slice.col_start + vis_col).min(term.row_len(slice.logical_row)),
        }
    }

    fn fallback_cell_in_slice(
        &self,
        slice: VisualRowSlice,
        x: f32,
        term: &TerminalBuffer,
        in_row_y: bool,
    ) -> CellHit {
        let row_len = term.row_len(slice.logical_row);
        if row_len == 0 {
            return CellHit {
                pos: TermPos {
                    row: slice.logical_row,
                    col: 0,
                },
                drag_pos: TermPos {
                    row: slice.logical_row,
                    col: 0,
                },
                in_text: false,
                in_row_y,
            };
        }
        let local_x = x - self.content_left;
        if local_x < 0.0 {
            return CellHit {
                pos: TermPos {
                    row: slice.logical_row,
                    col: slice.col_start.min(row_len - 1),
                },
                drag_pos: TermPos {
                    row: slice.logical_row,
                    col: slice.col_start.min(row_len),
                },
                in_text: false,
                in_row_y,
            };
        }
        let raw_vis_col = (local_x / self.cell_width).floor() as usize;
        let col = slice.col_start + raw_vis_col;
        let slice_text_end = slice.col_end.min(row_len);
        if col < slice_text_end {
            CellHit {
                pos: TermPos {
                    row: slice.logical_row,
                    col,
                },
                drag_pos: TermPos {
                    row: slice.logical_row,
                    col,
                },
                in_text: true,
                in_row_y,
            }
        } else {
            CellHit {
                pos: TermPos {
                    row: slice.logical_row,
                    col: slice_text_end.saturating_sub(1),
                },
                drag_pos: TermPos {
                    row: slice.logical_row,
                    col: slice_text_end,
                },
                in_text: false,
                in_row_y,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_terminal_pointer_selection(
    ctx: &egui::Context,
    app: &mut SerialBrokerApp,
    terminal_id: egui::Id,
    term_rect: egui::Rect,
    term_interact: &egui::Response,
    was_popup_open: bool,
    scroll_out: &egui::scroll_area::ScrollAreaOutput<()>,
    hit_ctx: &TerminalHitContext<'_>,
) {
    let (
        now_time,
        primary_pressed,
        primary_down,
        primary_released,
        pointer_pos,
        press_origin,
        mods,
    ) = ctx.input(|i| {
        (
            i.time,
            i.pointer.button_pressed(egui::PointerButton::Primary),
            i.pointer.button_down(egui::PointerButton::Primary),
            i.pointer.button_released(egui::PointerButton::Primary),
            i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            i.pointer.press_origin(),
            i.modifiers,
        )
    });

    let press_on_terminal = primary_pressed
        && !was_popup_open
        && app.dialog.is_none()
        && (term_interact.hovered()
            || term_interact.is_pointer_button_down_on()
            || term_interact.contains_pointer())
        && press_origin
            .or(pointer_pos)
            .is_some_and(|p| term_rect.contains(p));

    if press_on_terminal {
        if let Some(ptr) = press_origin.or(pointer_pos) {
            ctx.memory_mut(|m| m.request_focus(terminal_id));
            app.terminal_focused = true;

            let streak = if !mods.shift {
                match (
                    app.pointer_state.last_press_time,
                    app.pointer_state.last_press_pos,
                ) {
                    (Some(prev_t), Some(prev_p))
                        if (now_time - prev_t) >= 0.0
                            && (now_time - prev_t) <= MULTI_CLICK_MAX_INTERVAL_SEC
                            && prev_p.distance(ptr) <= MULTI_CLICK_MAX_DIST =>
                    {
                        (app.pointer_state.click_streak % 3) + 1
                    }
                    _ => 1,
                }
            } else {
                1
            };

            app.pointer_state.last_press_time = Some(now_time);
            app.pointer_state.last_press_pos = Some(ptr);
            app.pointer_state.click_streak = streak;
            app.pointer_state.anchor_evicted_base = app.session.terminal.evicted_lines();

            match streak {
                1 => {
                    let caret = hit_ctx.hit_test_caret(ptr, &app.session.terminal);
                    app.pointer_state.granularity = SelectionGranularity::Char;
                    app.pointer_state.active_drag = true;
                    app.pointer_state.word_anchor_in_text = false;

                    if mods.shift {
                        let base_anchor =
                            if let Some(existing_sel) = app.session.terminal.selection() {
                                if !existing_sel.is_empty() {
                                    let (sel_start, sel_end) = existing_sel.ordered();
                                    if caret < sel_start {
                                        sel_end
                                    } else {
                                        sel_start
                                    }
                                } else {
                                    app.pointer_state.anchor.unwrap_or(caret)
                                }
                            } else {
                                app.pointer_state.anchor.unwrap_or(caret)
                            };
                        app.pointer_state.anchor = Some(base_anchor);
                        if base_anchor == caret {
                            app.session.terminal.clear_selection();
                        } else {
                            app.session.terminal.set_selection(base_anchor, caret);
                        }
                    } else {
                        app.pointer_state.anchor = Some(caret);
                        app.session.terminal.clear_selection();
                        if let Some(cur_ptr) = pointer_pos {
                            if cur_ptr != ptr {
                                update_drag_selection(app, hit_ctx, caret, cur_ptr);
                            }
                        }
                    }
                }
                2 => {
                    let cell = hit_ctx.hit_test_cell(ptr, &app.session.terminal);
                    app.pointer_state.granularity = SelectionGranularity::Word;
                    app.pointer_state.active_drag = true;
                    app.pointer_state.word_anchor_in_text = cell.in_text;
                    app.pointer_state.anchor = Some(if cell.in_text {
                        cell.pos
                    } else {
                        cell.drag_pos
                    });
                    if cell.in_text {
                        app.session.terminal.select_word_at(cell.pos);
                        if let Some(sel) = app.session.terminal.selected_text() {
                            app.sync_primary_selection(&sel);
                        }
                    } else {
                        app.session.terminal.clear_selection();
                    }
                }
                _ => {
                    let cell = hit_ctx.hit_test_cell(ptr, &app.session.terminal);
                    app.pointer_state.granularity = SelectionGranularity::Line;
                    app.pointer_state.word_anchor_in_text = false;
                    if cell.in_row_y {
                        app.pointer_state.active_drag = true;
                        app.pointer_state.anchor = Some(TermPos {
                            row: cell.pos.row,
                            col: 0,
                        });
                        app.session.terminal.select_line(cell.pos.row);
                        if let Some(sel) = app.session.terminal.selected_text() {
                            app.sync_primary_selection(&sel);
                        }
                    } else {
                        app.pointer_state.active_drag = false;
                        app.session.terminal.clear_selection();
                    }
                }
            }
        }
    } else if app.pointer_state.active_drag && primary_down {
        if let (Some(anchor), Some(ptr)) = (app.pointer_state.anchor, pointer_pos) {
            update_drag_selection(app, hit_ctx, anchor, ptr);

            // Auto-scroll smoothly when dragging outside the visible terminal pane.
            let scroll_step_y = if ptr.y < term_rect.top() {
                -((term_rect.top() - ptr.y).min(64.0) * 0.5).max(hit_ctx.row_height * 0.4)
            } else if ptr.y > term_rect.bottom() {
                ((ptr.y - term_rect.bottom()).min(64.0) * 0.5).max(hit_ctx.row_height * 0.4)
            } else {
                0.0
            };
            let scroll_step_x = if !hit_ctx.effective_wrap {
                if ptr.x < term_rect.left() {
                    -((term_rect.left() - ptr.x).min(80.0) * 0.5).max(hit_ctx.cell_width * 1.5)
                } else if ptr.x > term_rect.right() {
                    ((ptr.x - term_rect.right()).min(80.0) * 0.5).max(hit_ctx.cell_width * 1.5)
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
    }

    if app.pointer_state.active_drag && (!primary_down || primary_released) {
        if primary_released {
            if let (Some(anchor), Some(ptr)) = (app.pointer_state.anchor, pointer_pos) {
                update_drag_selection(app, hit_ctx, anchor, ptr);
            }
        }
        app.pointer_state.active_drag = false;
        if let Some(sel) = app.session.terminal.selected_text() {
            app.sync_primary_selection(&sel);
        }
    }
}

fn update_drag_selection(
    app: &mut SerialBrokerApp,
    hit_ctx: &TerminalHitContext<'_>,
    anchor: TermPos,
    ptr: egui::Pos2,
) {
    match app.pointer_state.granularity {
        SelectionGranularity::Char => {
            let head = hit_ctx.hit_test_caret(ptr, &app.session.terminal);
            if head == anchor {
                app.session.terminal.clear_selection();
            } else {
                app.session.terminal.set_selection(anchor, head);
            }
        }
        SelectionGranularity::Word => {
            let head_cell = hit_ctx.hit_test_cell(ptr, &app.session.terminal);
            if !app.pointer_state.word_anchor_in_text
                && !head_cell.in_text
                && head_cell.drag_pos == anchor
            {
                app.session.terminal.clear_selection();
            } else {
                let head_target = if head_cell.in_text {
                    head_cell.pos
                } else {
                    head_cell.drag_pos
                };
                app.session.terminal.set_word_selection(anchor, head_target);
            }
        }
        SelectionGranularity::Line => {
            let head_cell = hit_ctx.hit_test_cell(ptr, &app.session.terminal);
            app.session
                .terminal
                .set_line_selection(anchor.row, head_cell.pos.row);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::configure_fonts;

    fn run_pointer_frame(
        ctx: &egui::Context,
        app: &mut SerialBrokerApp,
        time: f64,
        events: Vec<egui::Event>,
        modifiers: egui::Modifiers,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 800.0),
            )),
            time: Some(time),
            modifiers,
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.render_ui(ctx);
        });
    }

    #[test]
    fn headless_mouse_hit_testing_and_multiclick_selection_are_pixel_accurate() {
        let ctx = egui::Context::default();
        configure_fonts(&ctx);

        let mut app = SerialBrokerApp::new_headless(60);
        // Font size 14.0 previously caused >0.4px/char cumulative drift between
        // `Fonts::glyph_width` and `Galley` pixel-rounded advances (>4 chars off at col 85).
        app.config.ui.terminal_font_size = 14.0;
        app.config.ui.terminal_wrap = false;

        let prefix_85 = "0123456789".repeat(8) + "01234 ";
        let line0 = format!("{prefix_85}TARGET_85 tail_token");
        let line1 = "Tiếng Việt ─ 摘要：{\"ip\":\"192.168.1.42\",\"port\":2999}";
        let line2 = "alpha beta gamma";
        app.session
            .terminal
            .push_bytes(format!("{line0}\r\n{line1}\r\n{line2}").as_bytes());

        // Warm-up layout frame to measure exact Galley positions and row_rect.
        run_pointer_frame(&ctx, &mut app, 0.0, Vec::new(), egui::Modifiers::NONE);
        run_pointer_frame(&ctx, &mut app, 0.02, Vec::new(), egui::Modifiers::NONE);

        let row0_rect = app
            .pointer_state
            .last_first_row_rect
            .expect("row 0 rendered");
        let row_h = row0_rect.height();
        let font_id = egui::FontId::monospace(14.0);

        let galley_for_row = |app: &SerialBrokerApp, row: usize| -> std::sync::Arc<egui::Galley> {
            let job = app
                .session
                .terminal
                .build_row_layout_job(row, &font_id, false);
            ctx.fonts(|f| f.layout_job(job))
        };

        // 1. Far-column drag selection (`TARGET_85` at col 86..95): must match to the exact char!
        let g0 = galley_for_row(&app, 0);
        let glyphs0 = &g0.rows[0].glyphs;
        let target_start_col = 86;
        let target_end_col = 95; // exclusive (`TARGET_85` is 9 chars)
        let start_x = row0_rect.left() + glyphs0[target_start_col].pos.x + 1.0;
        let end_x = row0_rect.left() + glyphs0[target_end_col - 1].max_x() - 1.0;
        let y0 = row0_rect.center().y;

        run_pointer_frame(
            &ctx,
            &mut app,
            1.0,
            vec![
                egui::Event::PointerMoved(egui::pos2(start_x, y0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(start_x, y0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        run_pointer_frame(
            &ctx,
            &mut app,
            1.05,
            vec![
                egui::Event::PointerMoved(egui::pos2(end_x, y0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(end_x, y0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        assert_eq!(
            app.session.terminal.selected_text().as_deref(),
            Some("TARGET_85")
        );

        // 2. Sub-6px single-character drag (across just 1 character `'b'` in `"beta"` on row 2):
        // must NOT be swallowed by egui's 6px click-vs-drag hysteresis!
        let g2 = galley_for_row(&app, 2);
        let glyphs2 = &g2.rows[0].glyphs;
        let b_glyph = &glyphs2[6]; // 'b' of "beta"
        let y2 = row0_rect.top() + row_h * 2.5;
        let b_left = row0_rect.left() + b_glyph.pos.x + 1.0;
        let b_right = row0_rect.left() + b_glyph.max_x() - 1.0;
        assert!(
            (b_right - b_left) < 7.0,
            "single char drag distance is small"
        );

        run_pointer_frame(
            &ctx,
            &mut app,
            2.0,
            vec![
                egui::Event::PointerMoved(egui::pos2(b_left, y2)),
                egui::Event::PointerButton {
                    pos: egui::pos2(b_left, y2),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        run_pointer_frame(
            &ctx,
            &mut app,
            2.04,
            vec![
                egui::Event::PointerMoved(egui::pos2(b_right, y2)),
                egui::Event::PointerButton {
                    pos: egui::pos2(b_right, y2),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        assert_eq!(app.session.terminal.selected_text().as_deref(), Some("b"));

        // 3. Mixed Vietnamese + box-drawing + CJK row (row 1): double-click on `"192.168.1.42"`
        // hits the exact IPv4 cluster despite mixed-width preceding glyphs!
        let g1 = galley_for_row(&app, 1);
        let glyphs1 = &g1.rows[0].glyphs;
        let ip_char_col = line1[..line1.find("192.168.1.42").unwrap()].chars().count();
        // Click on the RIGHTMOST 90% of the final character `'2'` of `192.168.1.42`
        // (previously `.round()` rounded into `"` after `2`!).
        let ip_last_glyph = &glyphs1[ip_char_col + "192.168.1.42".len() - 1];
        let ip_right_edge_x =
            row0_rect.left() + ip_last_glyph.pos.x + ip_last_glyph.advance_width * 0.9;
        let y1 = row0_rect.top() + row_h * 1.5;

        // Click 1
        run_pointer_frame(
            &ctx,
            &mut app,
            3.0,
            vec![
                egui::Event::PointerMoved(egui::pos2(ip_right_edge_x, y1)),
                egui::Event::PointerButton {
                    pos: egui::pos2(ip_right_edge_x, y1),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(ip_right_edge_x, y1),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        // Click 2 (380ms later — comfortable human cadence) + drag onto `2999`!
        let port_char_col = line1[..line1.find("2999").unwrap()].chars().count();
        let port_mid_x = row0_rect.left() + glyphs1[port_char_col + 1].pos.x + 2.0;

        run_pointer_frame(
            &ctx,
            &mut app,
            3.38,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(ip_right_edge_x, y1),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            egui::Modifiers::NONE,
        );
        // Immediately on 2nd press (before release or drag), the IPv4 cluster is selected!
        assert_eq!(
            app.session.terminal.selected_text().as_deref(),
            Some("192.168.1.42")
        );

        // Dragging while holding 2nd press expands word-by-word to include `2999`!
        run_pointer_frame(
            &ctx,
            &mut app,
            3.42,
            vec![
                egui::Event::PointerMoved(egui::pos2(port_mid_x, y1)),
                egui::Event::PointerButton {
                    pos: egui::pos2(port_mid_x, y1),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        assert_eq!(
            app.session.terminal.selected_text().as_deref(),
            Some(r#"192.168.1.42","port":2999"#)
        );

        // 4. Triple-click on row 2 + drag up to row 1 selects both full lines!
        let x2 = row0_rect.left() + glyphs2[1].pos.x + 2.0;
        for (idx, t) in [5.0, 5.35].into_iter().enumerate() {
            let _ = idx;
            run_pointer_frame(
                &ctx,
                &mut app,
                t,
                vec![
                    egui::Event::PointerMoved(egui::pos2(x2, y2)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(x2, y2),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::PointerButton {
                        pos: egui::pos2(x2, y2),
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                egui::Modifiers::NONE,
            );
        }
        // 3rd press -> immediate full-line selection of row 2
        run_pointer_frame(
            &ctx,
            &mut app,
            5.70,
            vec![egui::Event::PointerButton {
                pos: egui::pos2(x2, y2),
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            egui::Modifiers::NONE,
        );
        assert_eq!(app.session.terminal.selected_text().as_deref(), Some(line2));
        assert_eq!(
            app.session.terminal.selection().map(|s| s.granularity),
            Some(SelectionGranularity::Line)
        );

        // Drag 3rd press upward to row 1 and release -> full lines 1 and 2 selected!
        run_pointer_frame(
            &ctx,
            &mut app,
            5.75,
            vec![
                egui::Event::PointerMoved(egui::pos2(x2, y1)),
                egui::Event::PointerButton {
                    pos: egui::pos2(x2, y1),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            egui::Modifiers::NONE,
        );
        assert_eq!(
            app.session.terminal.selected_text().as_deref(),
            Some(format!("{line1}\n{line2}").as_str())
        );
    }
}
