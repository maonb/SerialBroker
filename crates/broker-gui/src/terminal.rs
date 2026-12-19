//! Interactive VT100/ANSI terminal buffer and keyboard encoder for `broker-gui`.

use std::collections::VecDeque;

use eframe::egui;

/// Maximum number of completed scrollback lines retained in the terminal buffer.
pub const MAX_TERMINAL_LINES: usize = 2000;

/// Maximum number of character cells on a single terminal line.
pub const MAX_TERMINAL_LINE_CHARS: usize = 4096;

/// Maximum parameter buffer length for a single CSI escape sequence.
pub const MAX_CSI_PARAM_BYTES: usize = 64;

/// Dark terminal background color.
pub const TERMINAL_BG: egui::Color32 = egui::Color32::from_rgb(13, 17, 23);

/// Default terminal foreground color.
pub const TERMINAL_FG: egui::Color32 = egui::Color32::from_rgb(230, 237, 243);

/// Cursor highlight background color when the terminal pane is focused.
const CURSOR_BG: egui::Color32 = egui::Color32::from_rgb(56, 189, 248);

/// Cursor highlight foreground color when the terminal pane is focused.
const CURSOR_FG: egui::Color32 = egui::Color32::from_rgb(13, 17, 23);

/// Mouse text selection highlight background color.
const SELECTION_BG: egui::Color32 = egui::Color32::from_rgb(38, 79, 120);

/// Position inside the terminal buffer (`row` 0-indexed from top of scrollback, `col` in characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TermPos {
    pub row: usize,
    pub col: usize,
}

/// Active mouse text selection range inside `TerminalBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TermPos,
    pub head: TermPos,
}

impl TerminalSelection {
    /// Return `(start, end)` ordered from earlier to later position.
    pub fn ordered(self) -> (TermPos, TermPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }

    /// Returns true if the selection covers zero characters.
    pub fn is_empty(self) -> bool {
        self.anchor == self.head
    }
}

/// Line ending convention for serial TX (matching minicom / PuTTY / Linux terminals).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineEnding {
    #[default]
    Cr,
    Lf,
    CrLf,
}

impl LineEnding {
    /// Bytes sent when pressing `Enter` directly inside the interactive terminal.
    pub fn terminal_enter_bytes(self) -> &'static [u8] {
        match self {
            LineEnding::Cr => b"\r",
            LineEnding::Lf => b"\n",
            LineEnding::CrLf => b"\r\n",
        }
    }

    /// Human-readable label for UI selectors.
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Cr => "CR (\\r)",
            LineEnding::Lf => "LF (\\n)",
            LineEnding::CrLf => "CRLF (\\r\\n)",
        }
    }
}

/// A styled text run within a completed terminal line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: egui::Color32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AnsiState {
    Normal,
    Escape,
    Csi(Vec<u8>),
    Osc,
    OscEsc,
}

/// Bounded VT100/ANSI stream emulator suitable for serial consoles (U-Boot, Linux shell, Zephyr, AT).
pub struct TerminalBuffer {
    lines: VecDeque<Vec<TerminalSpan>>,
    current_cells: Vec<(char, egui::Color32)>,
    cursor_col: usize,
    fg_color: egui::Color32,
    bold: bool,
    ansi_state: AnsiState,
    selection: Option<TerminalSelection>,
    /// Trailing incomplete UTF-8 bytes waiting for the next serial read chunk.
    utf8_pending: Vec<u8>,
}

impl Default for TerminalBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalBuffer {
    /// Create an empty terminal buffer with bounded scrollback capacity.
    pub fn new() -> Self {
        Self {
            lines: VecDeque::with_capacity(MAX_TERMINAL_LINES),
            current_cells: Vec::new(),
            cursor_col: 0,
            fg_color: TERMINAL_FG,
            bold: false,
            ansi_state: AnsiState::Normal,
            selection: None,
            utf8_pending: Vec::with_capacity(4),
        }
    }

    /// Clear all scrollback lines, active line cells, selection, and ANSI parser state.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.current_cells.clear();
        self.cursor_col = 0;
        self.fg_color = TERMINAL_FG;
        self.bold = false;
        self.ansi_state = AnsiState::Normal;
        self.selection = None;
        self.utf8_pending.clear();
    }

    /// Feed incoming serial bytes into the terminal stream emulator,
    /// preserving multi-byte UTF-8 sequences split across UART read boundaries.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut combined;
        let mut slice = if self.utf8_pending.is_empty() {
            bytes
        } else {
            combined = std::mem::take(&mut self.utf8_pending);
            combined.extend_from_slice(bytes);
            combined.as_slice()
        };

        while !slice.is_empty() {
            match std::str::from_utf8(slice) {
                Ok(valid) => {
                    for ch in valid.chars() {
                        self.process_char(ch);
                    }
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&slice[..valid_up_to]) {
                            for ch in valid.chars() {
                                self.process_char(ch);
                            }
                        }
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            self.process_char('\u{FFFD}');
                            slice = &slice[valid_up_to + invalid_len..];
                        }
                        None => {
                            // Incomplete trailing multi-byte sequence: buffer for next chunk.
                            self.utf8_pending.extend_from_slice(&slice[valid_up_to..]);
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Feed locally typed bytes into the terminal when Local Echo is enabled.
    pub fn push_local_echo(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match b {
                0x08 | 0x7F => self.push_bytes(b"\x08 \x08"),
                b'\r' => self.push_bytes(b"\r\n"),
                _ => self.push_bytes(&[b]),
            }
        }
    }

    /// Current horizontal cursor column on the active line.
    #[allow(dead_code)]
    pub fn cursor_col(&self) -> usize {
        self.cursor_col
    }

    /// Total number of lines (completed + active line).
    pub fn line_count(&self) -> usize {
        self.lines.len() + 1
    }

    /// Number of character cells on row `row`.
    pub fn row_len(&self, row: usize) -> usize {
        if let Some(spans) = self.lines.get(row) {
            spans.iter().map(|s| s.text.chars().count()).sum()
        } else if row == self.lines.len() {
            self.current_cells.len()
        } else {
            0
        }
    }

    /// Set the active selection range.
    pub fn set_selection(&mut self, anchor: TermPos, head: TermPos) {
        self.selection = Some(TerminalSelection { anchor, head });
    }

    /// Clear any active text selection.
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Returns true if a non-empty text selection exists.
    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| !s.is_empty())
    }

    /// Select all text across scrollback and active line.
    pub fn select_all(&mut self) {
        let last_row = self.lines.len();
        let last_col = self.row_len(last_row);
        if last_row == 0 && last_col == 0 {
            self.selection = None;
        } else {
            self.selection = Some(TerminalSelection {
                anchor: TermPos { row: 0, col: 0 },
                head: TermPos {
                    row: last_row,
                    col: last_col,
                },
            });
        }
    }

    /// Select an entire row by index.
    pub fn select_line(&mut self, row: usize) {
        let clamped_row = row.min(self.lines.len());
        let end_col = self.row_len(clamped_row);
        self.selection = Some(TerminalSelection {
            anchor: TermPos {
                row: clamped_row,
                col: 0,
            },
            head: TermPos {
                row: clamped_row,
                col: end_col,
            },
        });
    }

    /// Select the contiguous non-whitespace word around `pos`.
    pub fn select_word_at(&mut self, pos: TermPos) {
        let row = pos.row.min(self.lines.len());
        let chars = self.row_chars(row);
        if chars.is_empty() {
            self.selection = None;
            return;
        }
        let col = pos.col.min(chars.len().saturating_sub(1));
        if chars[col].is_whitespace() {
            self.selection = Some(TerminalSelection {
                anchor: TermPos { row, col },
                head: TermPos { row, col: col + 1 },
            });
            return;
        }
        let mut start = col;
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let mut end = col + 1;
        while end < chars.len() && !chars[end].is_whitespace() {
            end += 1;
        }
        self.selection = Some(TerminalSelection {
            anchor: TermPos { row, col: start },
            head: TermPos { row, col: end },
        });
    }

    /// Extract the currently selected text, or `None` if nothing is selected.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        let max_row = self.lines.len();
        let start_row = start.row.min(max_row);
        let end_row = end.row.min(max_row);

        let mut out = String::new();
        for row in start_row..=end_row {
            if row > start_row {
                out.push('\n');
            }
            let chars = self.row_chars(row);
            let from = if row == start_row {
                start.col.min(chars.len())
            } else {
                0
            };
            let to = if row == end_row {
                end.col.min(chars.len())
            } else {
                chars.len()
            };
            if from < to {
                for &ch in &chars[from..to] {
                    out.push(ch);
                }
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    /// Extract plain text across scrollback and active line (for Copy All and tests).
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            for span in line {
                out.push_str(&span.text);
            }
            out.push('\n');
        }
        for (ch, _) in &self.current_cells {
            out.push(*ch);
        }
        out
    }

    /// Build a monospace `LayoutJob` for row `row`, applying selection highlight and active cursor.
    pub fn build_row_layout_job(
        &self,
        row: usize,
        font_id: &egui::FontId,
        show_cursor: bool,
    ) -> egui::text::LayoutJob {
        let mut job = egui::text::LayoutJob::default();
        let is_active_row = row == self.lines.len();

        let row_cells: Vec<(char, egui::Color32)> = if let Some(spans) = self.lines.get(row) {
            let mut cells = Vec::new();
            for span in spans {
                for ch in span.text.chars() {
                    cells.push((ch, span.fg));
                }
            }
            cells
        } else if is_active_row {
            self.current_cells.clone()
        } else {
            Vec::new()
        };

        let sel_range = self.selection_cols_for_row(row, row_cells.len());
        let cursor_col = if is_active_row && show_cursor {
            Some(self.cursor_col.min(MAX_TERMINAL_LINE_CHARS))
        } else {
            None
        };

        let display_len = match cursor_col {
            Some(c) => row_cells.len().max(c + 1),
            None => row_cells.len(),
        };

        if display_len == 0 {
            let bg = if sel_range.is_some() {
                SELECTION_BG
            } else {
                egui::Color32::TRANSPARENT
            };
            job.append(
                " ",
                0.0,
                egui::TextFormat {
                    font_id: font_id.clone(),
                    color: TERMINAL_FG,
                    background: bg,
                    ..Default::default()
                },
            );
            return job;
        }

        let mut run_text = String::new();
        let mut run_fg = TERMINAL_FG;
        let mut run_bg = egui::Color32::TRANSPARENT;

        for col in 0..display_len {
            let (ch, base_fg) = row_cells.get(col).copied().unwrap_or((' ', TERMINAL_FG));
            let is_cursor = cursor_col == Some(col);
            let is_selected = sel_range.is_some_and(|(s, e)| col >= s && col < e);

            let (fg, bg) = if is_cursor {
                (CURSOR_FG, CURSOR_BG)
            } else if is_selected {
                (base_fg, SELECTION_BG)
            } else {
                (base_fg, egui::Color32::TRANSPARENT)
            };

            if !run_text.is_empty() && (fg != run_fg || bg != run_bg) {
                job.append(
                    &run_text,
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: run_fg,
                        background: run_bg,
                        ..Default::default()
                    },
                );
                run_text.clear();
            }
            if run_text.is_empty() {
                run_fg = fg;
                run_bg = bg;
            }
            run_text.push(ch);
        }

        if !run_text.is_empty() {
            job.append(
                &run_text,
                0.0,
                egui::TextFormat {
                    font_id: font_id.clone(),
                    color: run_fg,
                    background: run_bg,
                    ..Default::default()
                },
            );
        }

        job
    }

    fn row_chars(&self, row: usize) -> Vec<char> {
        if let Some(spans) = self.lines.get(row) {
            spans.iter().flat_map(|s| s.text.chars()).collect()
        } else if row == self.lines.len() {
            self.current_cells.iter().map(|(ch, _)| *ch).collect()
        } else {
            Vec::new()
        }
    }

    fn selection_cols_for_row(&self, row: usize, line_len: usize) -> Option<(usize, usize)> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row {
            start.col.min(line_len)
        } else {
            0
        };
        let to = if row == end.row {
            end.col.min(line_len)
        } else {
            line_len
        };
        Some((from, to))
    }

    fn effective_fg(&self) -> egui::Color32 {
        if self.bold && self.fg_color == TERMINAL_FG {
            egui::Color32::WHITE
        } else {
            self.fg_color
        }
    }

    fn commit_current_line(&mut self) {
        if self.lines.len() >= MAX_TERMINAL_LINES {
            self.lines.pop_front();
            if let Some(ref mut sel) = self.selection {
                if sel.anchor.row == 0 && sel.head.row == 0 {
                    self.selection = None;
                } else {
                    sel.anchor.row = sel.anchor.row.saturating_sub(1);
                    sel.head.row = sel.head.row.saturating_sub(1);
                }
            }
        }
        let spans = cells_to_spans(&self.current_cells);
        self.lines.push_back(spans);
        self.current_cells.clear();
        self.cursor_col = 0;
    }

    fn write_printable(&mut self, ch: char) {
        if self.cursor_col >= MAX_TERMINAL_LINE_CHARS {
            return;
        }
        let fg = self.effective_fg();
        while self.current_cells.len() < self.cursor_col {
            self.current_cells.push((' ', TERMINAL_FG));
        }
        if self.cursor_col < self.current_cells.len() {
            self.current_cells[self.cursor_col] = (ch, fg);
        } else {
            self.current_cells.push((ch, fg));
        }
        self.cursor_col += 1;
    }

    fn process_char(&mut self, ch: char) {
        let state = std::mem::replace(&mut self.ansi_state, AnsiState::Normal);
        match state {
            AnsiState::Normal => match ch {
                '\x1b' => self.ansi_state = AnsiState::Escape,
                '\r' => self.cursor_col = 0,
                '\n' => self.commit_current_line(),
                '\x08' | '\x7f' => self.cursor_col = self.cursor_col.saturating_sub(1),
                '\t' => {
                    let spaces = 8 - (self.cursor_col % 8);
                    for _ in 0..spaces {
                        self.write_printable(' ');
                    }
                }
                '\x07' => {}
                c if c.is_control() => {}
                c => self.write_printable(c),
            },
            AnsiState::Escape => match ch {
                '[' => self.ansi_state = AnsiState::Csi(Vec::new()),
                ']' => self.ansi_state = AnsiState::Osc,
                _ => self.ansi_state = AnsiState::Normal,
            },
            AnsiState::Csi(mut params) => {
                if ('@'..='~').contains(&ch) {
                    self.execute_csi(&params, ch);
                    self.ansi_state = AnsiState::Normal;
                } else if params.len() < MAX_CSI_PARAM_BYTES && ch.is_ascii() {
                    params.push(ch as u8);
                    self.ansi_state = AnsiState::Csi(params);
                } else {
                    self.ansi_state = AnsiState::Normal;
                }
            }
            AnsiState::Osc => match ch {
                '\x07' => self.ansi_state = AnsiState::Normal,
                '\x1b' => self.ansi_state = AnsiState::OscEsc,
                _ => self.ansi_state = AnsiState::Osc,
            },
            AnsiState::OscEsc => {
                if ch == '\\' {
                    self.ansi_state = AnsiState::Normal;
                } else {
                    self.ansi_state = AnsiState::Osc;
                }
            }
        }
    }

    fn execute_csi(&mut self, params: &[u8], final_byte: char) {
        let param_str = String::from_utf8_lossy(params);
        let cleaned = param_str.trim_start_matches('?');

        match final_byte {
            'm' => {
                if cleaned.is_empty() {
                    self.fg_color = TERMINAL_FG;
                    self.bold = false;
                    return;
                }
                for part in cleaned.split(';') {
                    let code: u16 = part.parse().unwrap_or(0);
                    match code {
                        0 => {
                            self.fg_color = TERMINAL_FG;
                            self.bold = false;
                        }
                        1 => self.bold = true,
                        22 => self.bold = false,
                        30..=37 => self.fg_color = ansi_standard_color(code - 30, self.bold),
                        39 => self.fg_color = TERMINAL_FG,
                        90..=97 => self.fg_color = ansi_standard_color(code - 90, true),
                        _ => {}
                    }
                }
            }
            'K' => {
                let mode: u16 = cleaned.parse().unwrap_or(0);
                match mode {
                    0 => {
                        let cut = self.cursor_col.min(self.current_cells.len());
                        self.current_cells.truncate(cut);
                    }
                    1 => {
                        let end = self.cursor_col.min(self.current_cells.len());
                        for cell in &mut self.current_cells[..end] {
                            *cell = (' ', TERMINAL_FG);
                        }
                    }
                    2 => {
                        self.current_cells.clear();
                        self.cursor_col = 0;
                    }
                    _ => {}
                }
            }
            'J' => {
                let mode: u16 = cleaned.parse().unwrap_or(0);
                if mode == 2 || mode == 3 {
                    self.lines.clear();
                    self.current_cells.clear();
                    self.cursor_col = 0;
                    self.selection = None;
                } else if mode == 0 {
                    let cut = self.cursor_col.min(self.current_cells.len());
                    self.current_cells.truncate(cut);
                }
            }
            'D' => {
                let n: usize = cleaned.parse().unwrap_or(1).max(1);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            'C' => {
                let n: usize = cleaned.parse().unwrap_or(1).max(1);
                self.cursor_col = (self.cursor_col + n).min(self.current_cells.len());
            }
            'G' => {
                let col: usize = cleaned.parse().unwrap_or(1).max(1);
                self.cursor_col = (col - 1).min(self.current_cells.len());
            }
            'H' | 'f' => {
                // Cursor home on empty/top-left clears active line cursor position.
                if cleaned.is_empty() || cleaned == "1;1" {
                    self.cursor_col = 0;
                }
            }
            _ => {}
        }
    }
}

fn ansi_standard_color(idx: u16, bright: bool) -> egui::Color32 {
    match (idx, bright) {
        (0, false) => egui::Color32::from_rgb(72, 79, 88),
        (1, false) => egui::Color32::from_rgb(248, 81, 73),
        (2, false) => egui::Color32::from_rgb(63, 185, 80),
        (3, false) => egui::Color32::from_rgb(210, 153, 34),
        (4, false) => egui::Color32::from_rgb(88, 166, 255),
        (5, false) => egui::Color32::from_rgb(188, 140, 255),
        (6, false) => egui::Color32::from_rgb(57, 197, 207),
        (7, false) => TERMINAL_FG,
        (0, true) => egui::Color32::from_rgb(110, 118, 129),
        (1, true) => egui::Color32::from_rgb(255, 123, 114),
        (2, true) => egui::Color32::from_rgb(86, 211, 100),
        (3, true) => egui::Color32::from_rgb(227, 179, 65),
        (4, true) => egui::Color32::from_rgb(121, 192, 255),
        (5, true) => egui::Color32::from_rgb(210, 168, 255),
        (6, true) => egui::Color32::from_rgb(86, 212, 221),
        _ => egui::Color32::WHITE,
    }
}

fn cells_to_spans(cells: &[(char, egui::Color32)]) -> Vec<TerminalSpan> {
    let mut spans: Vec<TerminalSpan> = Vec::new();
    for &(ch, fg) in cells {
        if let Some(last) = spans.last_mut() {
            if last.fg == fg {
                last.text.push(ch);
                continue;
            }
        }
        let mut text = String::new();
        text.push(ch);
        spans.push(TerminalSpan { text, fg });
    }
    spans
}

/// Action returned by `encode_terminal_event` when the terminal pane is focused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalInputAction {
    SendBytes(Vec<u8>),
    PasteText(String),
    CopyToClipboard,
    RequestPaste,
    SelectAll,
    None,
}

/// Maximum bytes per paced paste chunk to avoid overflowing UART hardware RX FIFOs.
pub const MAX_PASTE_CHUNK_BYTES: usize = 256;

/// Normalize clipboard paste text to the configured serial line ending.
#[cfg(test)]
pub fn normalize_paste_bytes(text: &str, line_ending: LineEnding) -> Vec<u8> {
    let enter = line_ending.terminal_enter_bytes();
    let normalized_lf = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut bytes = Vec::with_capacity(normalized_lf.len());
    for (idx, part) in normalized_lf.split('\n').enumerate() {
        if idx > 0 {
            bytes.extend_from_slice(enter);
        }
        bytes.extend_from_slice(part.as_bytes());
    }
    bytes
}

/// Split clipboard paste text into line-by-line (and FIFO-safe) byte chunks
/// normalized to the configured serial line ending.
///
/// Each line keeps its own trailing line-ending bytes; if the original text does
/// not end with a newline, the final line is sent without a trailing Enter.
pub fn split_paste_chunks(text: &str, line_ending: LineEnding) -> Vec<Vec<u8>> {
    if text.is_empty() {
        return Vec::new();
    }
    let enter = line_ending.terminal_enter_bytes();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let parts: Vec<&str> = normalized.split('\n').collect();
    let last_idx = parts.len().saturating_sub(1);
    let mut chunks = Vec::new();

    for (idx, part) in parts.iter().enumerate() {
        let has_newline = idx < last_idx;
        if part.is_empty() && !has_newline {
            // Trailing empty slice after a final '\n' is already covered by the previous line's newline.
            continue;
        }
        let mut line_bytes = Vec::with_capacity(part.len() + enter.len());
        line_bytes.extend_from_slice(part.as_bytes());
        if has_newline {
            line_bytes.extend_from_slice(enter);
        }
        if line_bytes.len() <= MAX_PASTE_CHUNK_BYTES {
            chunks.push(line_bytes);
        } else {
            for slice in line_bytes.chunks(MAX_PASTE_CHUNK_BYTES) {
                chunks.push(slice.to_vec());
            }
        }
    }

    chunks
}

/// Encode an `egui::Event` into serial wire bytes (minicom / PuTTY direct-typing behavior).
pub fn encode_terminal_event(
    event: &egui::Event,
    current_modifiers: egui::Modifiers,
    line_ending: LineEnding,
) -> TerminalInputAction {
    match event {
        // `egui-winit` intercepts Ctrl+C as `Event::Copy` and Ctrl+X as `Event::Cut`.
        // Use Ctrl+Shift+C to copy to clipboard, and plain Ctrl+C to send SIGINT (0x03).
        egui::Event::Copy => {
            if current_modifiers.shift {
                TerminalInputAction::CopyToClipboard
            } else {
                TerminalInputAction::SendBytes(vec![0x03])
            }
        }
        egui::Event::Cut => TerminalInputAction::SendBytes(vec![0x18]),
        egui::Event::Paste(text) => {
            if text.is_empty() {
                TerminalInputAction::None
            } else {
                TerminalInputAction::PasteText(text.clone())
            }
        }
        egui::Event::Text(text) => {
            if text.is_empty() {
                TerminalInputAction::None
            } else {
                TerminalInputAction::SendBytes(text.as_bytes().to_vec())
            }
        }
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if modifiers.ctrl && modifiers.shift && !modifiers.alt && *key == egui::Key::A {
                return TerminalInputAction::SelectAll;
            }
            if modifiers.ctrl && modifiers.shift && !modifiers.alt && *key == egui::Key::V {
                return TerminalInputAction::RequestPaste;
            }
            if *key == egui::Key::Insert {
                if modifiers.shift && !modifiers.ctrl {
                    return TerminalInputAction::RequestPaste;
                }
                if modifiers.ctrl && !modifiers.shift {
                    return TerminalInputAction::CopyToClipboard;
                }
            }
            if modifiers.ctrl && !modifiers.alt && !modifiers.shift {
                if let Some(ctrl_byte) = ctrl_key_byte(*key) {
                    return TerminalInputAction::SendBytes(vec![ctrl_byte]);
                }
            }

            if modifiers.alt && !modifiers.ctrl && *key == egui::Key::Backspace {
                return TerminalInputAction::SendBytes(b"\x1b\x7f".to_vec());
            }

            let bytes: Option<&[u8]> = match key {
                egui::Key::Enter => Some(line_ending.terminal_enter_bytes()),
                egui::Key::Backspace => Some(&[0x7F]),
                egui::Key::Tab => Some(b"\t"),
                egui::Key::Escape => Some(&[0x1B]),
                egui::Key::ArrowUp => Some(b"\x1b[A"),
                egui::Key::ArrowDown => Some(b"\x1b[B"),
                egui::Key::ArrowRight => Some(b"\x1b[C"),
                egui::Key::ArrowLeft => Some(b"\x1b[D"),
                egui::Key::Home => Some(b"\x1b[H"),
                egui::Key::End => Some(b"\x1b[F"),
                egui::Key::Delete => Some(b"\x1b[3~"),
                egui::Key::PageUp => Some(b"\x1b[5~"),
                egui::Key::PageDown => Some(b"\x1b[6~"),
                egui::Key::F1 => Some(b"\x1bOP"),
                egui::Key::F2 => Some(b"\x1bOQ"),
                egui::Key::F3 => Some(b"\x1bOR"),
                egui::Key::F4 => Some(b"\x1bOS"),
                egui::Key::F5 => Some(b"\x1b[15~"),
                egui::Key::F6 => Some(b"\x1b[17~"),
                egui::Key::F7 => Some(b"\x1b[18~"),
                egui::Key::F8 => Some(b"\x1b[19~"),
                egui::Key::F9 => Some(b"\x1b[20~"),
                egui::Key::F10 => Some(b"\x1b[21~"),
                egui::Key::F11 => Some(b"\x1b[23~"),
                egui::Key::F12 => Some(b"\x1b[24~"),
                _ => None,
            };

            match bytes {
                Some(b) => TerminalInputAction::SendBytes(b.to_vec()),
                None => TerminalInputAction::None,
            }
        }
        _ => TerminalInputAction::None,
    }
}

fn ctrl_key_byte(key: egui::Key) -> Option<u8> {
    match key {
        egui::Key::Space => Some(0x00),
        egui::Key::A => Some(0x01),
        egui::Key::B => Some(0x02),
        egui::Key::C => Some(0x03),
        egui::Key::D => Some(0x04),
        egui::Key::E => Some(0x05),
        egui::Key::F => Some(0x06),
        egui::Key::G => Some(0x07),
        egui::Key::H => Some(0x08),
        egui::Key::I => Some(0x09),
        egui::Key::J => Some(0x0A),
        egui::Key::K => Some(0x0B),
        egui::Key::L => Some(0x0C),
        egui::Key::M => Some(0x0D),
        egui::Key::N => Some(0x0E),
        egui::Key::O => Some(0x0F),
        egui::Key::P => Some(0x10),
        egui::Key::Q => Some(0x11),
        egui::Key::R => Some(0x12),
        egui::Key::S => Some(0x13),
        egui::Key::T => Some(0x14),
        egui::Key::U => Some(0x15),
        egui::Key::V => Some(0x16),
        egui::Key::W => Some(0x17),
        egui::Key::X => Some(0x18),
        egui::Key::Y => Some(0x19),
        egui::Key::Z => Some(0x1A),
        egui::Key::OpenBracket => Some(0x1B),
        egui::Key::Backslash => Some(0x1C),
        egui::Key::CloseBracket => Some(0x1D),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_buffer_handles_crlf_and_cr_overwrite() {
        let mut term = TerminalBuffer::new();
        term.push_bytes(b"line1\r\nloading 10%\rloading 99%\r\n");
        assert_eq!(term.plain_text(), "line1\nloading 99%\n");
        assert_eq!(term.lines.len(), 2);
    }

    #[test]
    fn terminal_buffer_handles_backspace_edit() {
        let mut term = TerminalBuffer::new();
        term.push_bytes(b"helx\x08 \x08lo");
        assert_eq!(term.plain_text(), "hello");
    }

    #[test]
    fn terminal_buffer_parses_ansi_colors_osc_and_clear() {
        let mut term = TerminalBuffer::new();
        term.push_bytes(b"\x1b]0;shell-title\x07\x1b[32mOK\x1b[0m\r\n");
        assert_eq!(term.plain_text(), "OK\n");
        assert_eq!(term.lines[0][0].fg, ansi_standard_color(2, false));

        // Erase to end of line
        term.push_bytes(b"abcdef\x1b[3D\x1b[K");
        assert_eq!(term.plain_text(), "OK\nabc");

        // Clear display
        term.push_bytes(b"\x1b[2Jprompt> ");
        assert_eq!(term.plain_text(), "prompt> ");
    }

    #[test]
    fn terminal_buffer_evicts_oldest_lines_at_capacity() {
        let mut term = TerminalBuffer::new();
        for i in 0..(MAX_TERMINAL_LINES + 50) {
            term.push_bytes(format!("row-{i}\r\n").as_bytes());
        }
        assert_eq!(term.lines.len(), MAX_TERMINAL_LINES);
        let first_line: String = term.lines[0].iter().map(|s| s.text.as_str()).collect();
        assert_eq!(first_line, "row-50");
    }

    #[test]
    fn terminal_selection_single_and_multiline_word_and_line() {
        let mut term = TerminalBuffer::new();
        term.push_bytes(b"alpha beta gamma\r\ndelta epsilon\r\nzeta");

        // Single-line drag selection (including reversed anchor/head)
        term.set_selection(TermPos { row: 0, col: 10 }, TermPos { row: 0, col: 6 });
        assert_eq!(term.selected_text().as_deref(), Some("beta"));

        // Multi-line selection across rows 0..=2
        term.set_selection(TermPos { row: 0, col: 11 }, TermPos { row: 2, col: 2 });
        assert_eq!(
            term.selected_text().as_deref(),
            Some("gamma\ndelta epsilon\nze")
        );

        // Word selection
        term.select_word_at(TermPos { row: 1, col: 8 });
        assert_eq!(term.selected_text().as_deref(), Some("epsilon"));

        // Line selection
        term.select_line(1);
        assert_eq!(term.selected_text().as_deref(), Some("delta epsilon"));

        // Select all
        term.select_all();
        assert_eq!(
            term.selected_text().as_deref(),
            Some("alpha beta gamma\ndelta epsilon\nzeta")
        );

        // Row layout job renders without panic
        let font_id = egui::FontId::monospace(13.5);
        let job = term.build_row_layout_job(0, &font_id, false);
        assert!(!job.text.is_empty());

        // Selection shifts cleanly when scrollback evicts oldest line
        let mut bounded = TerminalBuffer::new();
        for i in 0..MAX_TERMINAL_LINES {
            bounded.push_bytes(format!("L{i}\r\n").as_bytes());
        }
        bounded.set_selection(TermPos { row: 5, col: 0 }, TermPos { row: 5, col: 2 });
        bounded.push_bytes(b"overflow\r\n");
        assert_eq!(bounded.selected_text().as_deref(), Some("L5"));
    }

    #[test]
    fn encode_terminal_event_maps_ctrl_c_paste_and_navigation_keys() {
        // Plain Ctrl+C (Event::Copy without shift) -> SIGINT 0x03
        assert_eq!(
            encode_terminal_event(&egui::Event::Copy, egui::Modifiers::CTRL, LineEnding::Cr),
            TerminalInputAction::SendBytes(vec![0x03])
        );

        // Ctrl+Shift+C -> CopyToClipboard
        assert_eq!(
            encode_terminal_event(
                &egui::Event::Copy,
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                LineEnding::Cr,
            ),
            TerminalInputAction::CopyToClipboard
        );

        // Ctrl+X -> 0x18
        assert_eq!(
            encode_terminal_event(&egui::Event::Cut, egui::Modifiers::CTRL, LineEnding::Cr),
            TerminalInputAction::SendBytes(vec![0x18])
        );

        // Paste returns PasteText so multi-line pastes flow through the paced paste queue
        assert_eq!(
            encode_terminal_event(
                &egui::Event::Paste("uname -a\r\nid".to_string()),
                egui::Modifiers::NONE,
                LineEnding::Cr,
            ),
            TerminalInputAction::PasteText("uname -a\r\nid".to_string())
        );
        assert_eq!(
            normalize_paste_bytes("uname -a\r\nid", LineEnding::Cr),
            b"uname -a\rid".to_vec()
        );

        // Key::Enter, Backspace, Tab, Escape, ArrowUp, Ctrl+D, Text
        let enter_ev = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(
            encode_terminal_event(&enter_ev, egui::Modifiers::NONE, LineEnding::CrLf),
            TerminalInputAction::SendBytes(b"\r\n".to_vec())
        );

        let bs_ev = egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(
            encode_terminal_event(&bs_ev, egui::Modifiers::NONE, LineEnding::Cr),
            TerminalInputAction::SendBytes(vec![0x7F])
        );

        let up_ev = egui::Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(
            encode_terminal_event(&up_ev, egui::Modifiers::NONE, LineEnding::Cr),
            TerminalInputAction::SendBytes(b"\x1b[A".to_vec())
        );

        let ctrl_d_ev = egui::Event::Key {
            key: egui::Key::D,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        assert_eq!(
            encode_terminal_event(&ctrl_d_ev, egui::Modifiers::CTRL, LineEnding::Cr),
            TerminalInputAction::SendBytes(vec![0x04])
        );

        assert_eq!(
            encode_terminal_event(
                &egui::Event::Text("ls -la".to_string()),
                egui::Modifiers::NONE,
                LineEnding::Cr,
            ),
            TerminalInputAction::SendBytes(b"ls -la".to_vec())
        );

        let ctrl_backslash = egui::Event::Key {
            key: egui::Key::Backslash,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        assert_eq!(
            encode_terminal_event(&ctrl_backslash, egui::Modifiers::CTRL, LineEnding::Cr),
            TerminalInputAction::SendBytes(vec![0x1C])
        );

        let alt_bs = egui::Event::Key {
            key: egui::Key::Backspace,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::ALT,
        };
        assert_eq!(
            encode_terminal_event(&alt_bs, egui::Modifiers::ALT, LineEnding::Cr),
            TerminalInputAction::SendBytes(b"\x1b\x7f".to_vec())
        );

        let f1_ev = egui::Event::Key {
            key: egui::Key::F1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(
            encode_terminal_event(&f1_ev, egui::Modifiers::NONE, LineEnding::Cr),
            TerminalInputAction::SendBytes(b"\x1bOP".to_vec())
        );

        let shift_insert = egui::Event::Key {
            key: egui::Key::Insert,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        };
        assert_eq!(
            encode_terminal_event(&shift_insert, egui::Modifiers::SHIFT, LineEnding::Cr),
            TerminalInputAction::RequestPaste
        );

        let ctrl_insert = egui::Event::Key {
            key: egui::Key::Insert,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        };
        assert_eq!(
            encode_terminal_event(&ctrl_insert, egui::Modifiers::CTRL, LineEnding::Cr),
            TerminalInputAction::CopyToClipboard
        );

        let ctrl_shift_a = egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
        };
        assert_eq!(
            encode_terminal_event(
                &ctrl_shift_a,
                egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
                LineEnding::Cr,
            ),
            TerminalInputAction::SelectAll
        );
    }

    #[test]
    fn terminal_buffer_decodes_split_utf8_cjk_and_vietnamese_chunks() {
        let mut term = TerminalBuffer::new();
        let sample = "摘要：\r\n  升级：0，新安装：0，不升级：54\r\nTiếng Việt: ệ ồ ữ\r\n";
        // Feed 1 byte at a time to stress-test multi-byte UTF-8 boundary reassembly.
        for b in sample.as_bytes() {
            term.push_bytes(&[*b]);
        }
        assert_eq!(
            term.plain_text(),
            "摘要：\n  升级：0，新安装：0，不升级：54\nTiếng Việt: ệ ồ ữ\n"
        );
    }

    #[test]
    fn split_paste_chunks_handles_multiline_and_long_lines() {
        // Multi-line without trailing newline: last line does not auto-send Enter
        let chunks = split_paste_chunks("echo 1\r\necho 2\recho 3", LineEnding::Cr);
        assert_eq!(
            chunks,
            vec![
                b"echo 1\r".to_vec(),
                b"echo 2\r".to_vec(),
                b"echo 3".to_vec()
            ]
        );

        // Multi-line with trailing newline: every line ends with configured line ending
        let chunks = split_paste_chunks("ls\npwd\n", LineEnding::CrLf);
        assert_eq!(chunks, vec![b"ls\r\n".to_vec(), b"pwd\r\n".to_vec()]);

        // Single line longer than MAX_PASTE_CHUNK_BYTES is split into FIFO-safe chunks
        let long = "a".repeat(MAX_PASTE_CHUNK_BYTES + 40);
        let chunks = split_paste_chunks(&long, LineEnding::Cr);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), MAX_PASTE_CHUNK_BYTES);
        assert_eq!(chunks[1].len(), 40);
    }
}
