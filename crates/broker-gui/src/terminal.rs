//! Interactive VT100/ANSI terminal buffer and keyboard encoder for `broker-gui`.

use std::collections::VecDeque;
use std::sync::Arc;

use eframe::egui;

/// Default terminal viewport rows (standard VT100 height).
pub const DEFAULT_TERM_ROWS: usize = 24;

/// Default terminal viewport columns (standard VT100 width).
pub const DEFAULT_TERM_COLS: usize = 80;

/// Minimum/maximum dynamically resized terminal dimensions.
pub const MIN_TERM_ROWS: usize = 5;
pub const MAX_TERM_ROWS: usize = 200;
pub const MIN_TERM_COLS: usize = 20;
pub const MAX_TERM_COLS: usize = 500;

/// Maximum number of completed scrollback lines retained in the terminal buffer.
pub const MAX_TERMINAL_LINES: usize = 2000;

/// Maximum characters stored in a single logical primary-screen line before hard-wrapping.
/// Protects memory against chips streaming continuously without newlines while keeping
/// very long lines (JSON, hex dumps, debug tables) intact for soft-wrap or horizontal scroll.
pub const MAX_LINE_COLS: usize = 8192;

/// Maximum parameter buffer length for a single CSI escape sequence.
pub const MAX_CSI_PARAM_BYTES: usize = 64;

/// Maximum queued terminal query responses (DSR/DA) to enforce bounded memory.
const MAX_PENDING_RESPONSES: usize = 64;

/// Dark terminal background color.
pub const TERMINAL_BG: egui::Color32 = egui::Color32::from_rgb(13, 17, 23);

/// Default terminal foreground color.
pub const TERMINAL_FG: egui::Color32 = egui::Color32::from_rgb(230, 237, 243);

/// Cursor highlight background color when the terminal pane is focused.
const CURSOR_BG: egui::Color32 = egui::Color32::from_rgb(56, 189, 248);

/// Cursor highlight foreground color when the terminal pane is focused.
const CURSOR_FG: egui::Color32 = egui::Color32::from_rgb(13, 17, 23);

/// Mouse text selection highlight background color.
pub const SELECTION_BG: egui::Color32 = egui::Color32::from_rgb(38, 79, 120);

/// Search match highlight colors (non-active matches).
const SEARCH_MATCH_BG: egui::Color32 = egui::Color32::from_rgb(97, 74, 24);
const SEARCH_MATCH_FG: egui::Color32 = egui::Color32::from_rgb(255, 244, 214);

/// Active (currently focused) search match highlight colors.
const SEARCH_ACTIVE_BG: egui::Color32 = egui::Color32::from_rgb(235, 168, 36);
const SEARCH_ACTIVE_FG: egui::Color32 = egui::Color32::from_rgb(13, 17, 23);

/// A single search match inside `TerminalBuffer` (`[col_start..col_end)` in char columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchMatch {
    pub row: usize,
    pub col_start: usize,
    pub col_end: usize,
}

/// Active search highlight context passed when rendering a terminal row.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchHighlight<'a> {
    pub matches: &'a [SearchMatch],
    pub active_match: Option<usize>,
}

/// Position inside the terminal buffer (`row` 0-indexed from top of scrollback, `col` in characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TermPos {
    pub row: usize,
    pub col: usize,
}

/// Granularity of an active mouse text selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionGranularity {
    #[default]
    Char,
    Word,
    Line,
}

/// Visual selection fill to paint after the last character of a rendered row slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailingSelectionFill {
    None,
    /// Highlight 1 cell past the end of text to indicate the row's newline is selected.
    NewlineCell,
    /// Highlight across the full remaining width of the terminal row (triple-click line select).
    FullRow,
}

/// Active mouse text selection range inside `TerminalBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSelection {
    pub anchor: TermPos,
    pub head: TermPos,
    pub granularity: SelectionGranularity,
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

    /// Returns true if the selection covers nothing.
    pub fn is_empty(self) -> bool {
        self.granularity != SelectionGranularity::Line && self.anchor == self.head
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

/// A styled text run within a completed scrollback line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub text: String,
    pub fg: egui::Color32,
    pub bg: egui::Color32,
    pub underline: bool,
}

/// A completed scrollback line with cached character length for O(1) wrap/scroll calculations.
#[derive(Debug, Clone)]
struct ScrollbackLine {
    spans: Vec<TerminalSpan>,
    char_len: usize,
}

/// One visual row slice mapped to a logical terminal row (`[col_start..col_end)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualRowSlice {
    pub logical_row: usize,
    pub col_start: usize,
    pub col_end: usize,
    pub is_continuation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TermCell {
    ch: char,
    fg: egui::Color32,
    bg: egui::Color32,
    bold: bool,
    dim: bool,
    underline: bool,
    inverse: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self::blank(egui::Color32::TRANSPARENT)
    }
}

impl TermCell {
    fn blank(bg: egui::Color32) -> Self {
        Self {
            ch: ' ',
            fg: TERMINAL_FG,
            bg,
            bold: false,
            dim: false,
            underline: false,
            inverse: false,
        }
    }

    fn is_default_blank(&self) -> bool {
        self.ch == ' ' && self.bg == egui::Color32::TRANSPARENT && !self.inverse && !self.underline
    }

    fn effective_colors(&self) -> (egui::Color32, egui::Color32) {
        let mut fg = if self.bold && self.fg == TERMINAL_FG {
            egui::Color32::WHITE
        } else {
            self.fg
        };
        if self.dim {
            fg = dim_color(fg);
        }
        let mut bg = self.bg;
        if self.inverse {
            let new_fg = if bg == egui::Color32::TRANSPARENT {
                TERMINAL_BG
            } else {
                bg
            };
            let new_bg = fg;
            fg = new_fg;
            bg = new_bg;
        }
        (fg, bg)
    }
}

#[derive(Debug, Clone, Copy)]
struct SavedCursor {
    row: usize,
    col: usize,
    fg_color: egui::Color32,
    bg_color: egui::Color32,
    bold: bool,
    dim: bool,
    underline: bool,
    inverse: bool,
    origin_mode: bool,
    auto_wrap: bool,
    g0_dec_graphics: bool,
}

#[derive(Debug, Clone)]
struct ScreenGrid {
    rows: usize,
    cols: usize,
    preserve_long_lines: bool,
    cells: Vec<Vec<TermCell>>,
    cursor_row: usize,
    cursor_col: usize,
    pending_wrap: bool,
    scroll_top: usize,
    scroll_bottom: usize,
    saved_cursor: Option<SavedCursor>,
}

impl ScreenGrid {
    fn new(rows: usize, cols: usize, preserve_long_lines: bool) -> Self {
        let rows = rows.clamp(MIN_TERM_ROWS, MAX_TERM_ROWS);
        let cols = cols.clamp(MIN_TERM_COLS, MAX_TERM_COLS);
        Self {
            rows,
            cols,
            preserve_long_lines,
            cells: vec![vec![TermCell::default(); cols]; rows],
            cursor_row: 0,
            cursor_col: 0,
            pending_wrap: false,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            saved_cursor: None,
        }
    }

    fn clear_all(&mut self, bg: egui::Color32) {
        let blank = TermCell::blank(bg);
        for row in &mut self.cells {
            row.truncate(self.cols);
            if row.len() < self.cols {
                row.resize(self.cols, blank);
            }
            row.fill(blank);
        }
        self.pending_wrap = false;
    }

    fn reset(&mut self) {
        self.clear_all(egui::Color32::TRANSPARENT);
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.saved_cursor = None;
    }

    fn resize(
        &mut self,
        new_rows: usize,
        new_cols: usize,
        mut scrollback_sink: Option<&mut VecDeque<ScrollbackLine>>,
    ) -> usize {
        let new_rows = new_rows.clamp(MIN_TERM_ROWS, MAX_TERM_ROWS);
        let new_cols = new_cols.clamp(MIN_TERM_COLS, MAX_TERM_COLS);
        let mut evicted = 0usize;

        if new_cols != self.cols {
            for row in &mut self.cells {
                if self.preserve_long_lines {
                    // Never truncate non-blank characters on the primary screen when narrowing.
                    let keep = row_trimmed_len(row).max(new_cols);
                    row.resize(keep, TermCell::default());
                } else {
                    row.resize(new_cols, TermCell::default());
                }
            }
            self.cols = new_cols;
        }

        if new_rows < self.rows {
            // If cursor would fall below the new viewport, scroll top rows into scrollback.
            let overflow = (self.cursor_row + 1).saturating_sub(new_rows);
            if overflow > 0 {
                if let Some(ref mut sb) = scrollback_sink {
                    for row in self.cells.iter().take(overflow) {
                        if push_scrollback_row(sb, row) {
                            evicted += 1;
                        }
                    }
                }
                self.cells.drain(0..overflow);
                self.cursor_row = self.cursor_row.saturating_sub(overflow);
            }
            self.cells.truncate(new_rows);
            self.rows = new_rows;
        } else if new_rows > self.rows {
            let extra = new_rows - self.rows;
            self.cells
                .extend((0..extra).map(|_| vec![TermCell::default(); self.cols]));
            self.rows = new_rows;
        }

        self.scroll_top = 0;
        self.scroll_bottom = self.rows.saturating_sub(1);
        self.cursor_row = self.cursor_row.min(self.rows.saturating_sub(1));
        let max_col = if self.preserve_long_lines {
            MAX_LINE_COLS.saturating_sub(1)
        } else {
            self.cols.saturating_sub(1)
        };
        self.cursor_col = self.cursor_col.min(max_col);
        self.pending_wrap = false;
        evicted
    }

    fn visible_row_count(&self) -> usize {
        let mut max_row = self.cursor_row;
        for (idx, row) in self.cells.iter().enumerate().rev() {
            if idx <= max_row {
                break;
            }
            if row.iter().any(|c| !c.is_default_blank()) {
                max_row = idx;
                break;
            }
        }
        (max_row + 1).min(self.rows)
    }

    fn scroll_up_region(
        &mut self,
        count: usize,
        bg: egui::Color32,
        mut scrollback_sink: Option<&mut VecDeque<ScrollbackLine>>,
    ) -> usize {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return 0;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        let mut evicted = 0usize;
        for _ in 0..n {
            let removed = self.cells.remove(top);
            if top == 0 {
                if let Some(ref mut sb) = scrollback_sink {
                    if push_scrollback_row(sb, &removed) {
                        evicted += 1;
                    }
                }
            }
            self.cells
                .insert(bottom, vec![TermCell::blank(bg); self.cols]);
        }
        evicted
    }

    fn scroll_down_region(&mut self, count: usize, bg: egui::Color32) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let region_len = bottom - top + 1;
        let n = count.min(region_len);
        for _ in 0..n {
            self.cells.remove(bottom);
            self.cells.insert(top, vec![TermCell::blank(bg); self.cols]);
        }
    }
}

fn push_scrollback_row(scrollback: &mut VecDeque<ScrollbackLine>, row: &[TermCell]) -> bool {
    let evicted = if scrollback.len() >= MAX_TERMINAL_LINES {
        scrollback.pop_front();
        true
    } else {
        false
    };
    let trimmed_len = row_trimmed_len(row);
    let spans = cells_to_spans(&row[..trimmed_len]);
    scrollback.push_back(ScrollbackLine {
        spans,
        char_len: trimmed_len,
    });
    evicted
}

fn row_trimmed_len(row: &[TermCell]) -> usize {
    row.iter()
        .rposition(|c| !c.is_default_blank())
        .map_or(0, |idx| idx + 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnsiState {
    Normal,
    Escape,
    EscCharset,
    Csi,
    Osc,
    OscEsc,
    StringSeq,
    StringSeqEsc,
}

#[derive(Debug)]
struct VisualRowsCache {
    revision: u64,
    view_cols: usize,
    wrap: bool,
    show_cursor: bool,
    valid: bool,
    rows: Arc<[VisualRowSlice]>,
}

impl Default for VisualRowsCache {
    fn default() -> Self {
        Self {
            revision: 0,
            view_cols: 0,
            wrap: false,
            show_cursor: false,
            valid: false,
            rows: Arc::from(Vec::new()),
        }
    }
}

/// Bounded VT100/ANSI 2D terminal emulator suitable for serial consoles, shells, and full-screen TUIs (`vi`, `nano`, `htop`, `clear`).
pub struct TerminalBuffer {
    /// Completed scrollback lines above the primary viewport.
    lines: VecDeque<ScrollbackLine>,
    primary: ScreenGrid,
    alternate: ScreenGrid,
    in_alt_screen: bool,
    fg_color: egui::Color32,
    bg_color: egui::Color32,
    bold: bool,
    dim: bool,
    underline: bool,
    inverse: bool,
    origin_mode: bool,
    auto_wrap: bool,
    cursor_visible: bool,
    application_cursor_keys: bool,
    g0_dec_graphics: bool,
    ansi_state: AnsiState,
    /// Reusable CSI parameter byte buffer (zero allocations per escape sequence).
    csi_params: Vec<u8>,
    selection: Option<TerminalSelection>,
    /// Trailing incomplete UTF-8 bytes waiting for the next serial read chunk.
    utf8_pending: Vec<u8>,
    /// Outbound terminal responses (e.g., DSR `\x1b[row;colR`, DA `\x1b[?1;2c`).
    pending_responses: Vec<Vec<u8>>,
    /// Monotonic revision bumped whenever terminal text content changes.
    revision: u64,
    /// Cumulative number of scrollback lines evicted since creation or last `clear()`.
    evicted_lines: u64,
    /// Cached `build_visual_rows` output keyed by `(revision, view_cols, wrap, show_cursor)`.
    visual_rows_cache: VisualRowsCache,
    /// Cached `max_row_len` keyed by `revision`.
    max_row_len_cache: Option<(u64, usize)>,
}

impl Default for TerminalBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalBuffer {
    /// Create an empty terminal buffer with default 24x80 viewport and bounded scrollback.
    pub fn new() -> Self {
        Self {
            lines: VecDeque::with_capacity(MAX_TERMINAL_LINES),
            primary: ScreenGrid::new(DEFAULT_TERM_ROWS, DEFAULT_TERM_COLS, true),
            alternate: ScreenGrid::new(DEFAULT_TERM_ROWS, DEFAULT_TERM_COLS, false),
            in_alt_screen: false,
            fg_color: TERMINAL_FG,
            bg_color: egui::Color32::TRANSPARENT,
            bold: false,
            dim: false,
            underline: false,
            inverse: false,
            origin_mode: false,
            auto_wrap: true,
            cursor_visible: true,
            application_cursor_keys: false,
            g0_dec_graphics: false,
            ansi_state: AnsiState::Normal,
            csi_params: Vec::with_capacity(MAX_CSI_PARAM_BYTES),
            selection: None,
            utf8_pending: Vec::with_capacity(4),
            pending_responses: Vec::new(),
            revision: 0,
            evicted_lines: 0,
            visual_rows_cache: VisualRowsCache::default(),
            max_row_len_cache: None,
        }
    }

    /// Monotonic revision number incremented on every content change.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Cumulative number of scrollback lines evicted since creation or last `clear()`.
    pub fn evicted_lines(&self) -> u64 {
        self.evicted_lines
    }

    fn record_scrollback_evictions(&mut self, evicted: usize) {
        if evicted == 0 {
            return;
        }
        self.evicted_lines = self.evicted_lines.saturating_add(evicted as u64);
        if let Some(ref mut sel) = self.selection {
            let (start, end) = sel.ordered();
            if end.row < evicted {
                self.selection = None;
            } else {
                sel.anchor.row = sel.anchor.row.saturating_sub(evicted);
                sel.head.row = sel.head.row.saturating_sub(evicted);
                if start.row < evicted {
                    if sel.anchor <= sel.head {
                        sel.anchor.col = 0;
                    } else {
                        sel.head.col = 0;
                    }
                }
            }
        }
    }

    /// Current viewport dimensions `(rows, cols)`.
    pub fn size(&self) -> (usize, usize) {
        (self.primary.rows, self.primary.cols)
    }

    /// Whether the alternate screen buffer (e.g. `vi`, `nano`, `htop`) is currently active.
    pub fn in_alt_screen(&self) -> bool {
        self.in_alt_screen
    }

    /// Whether DECCKM (Application Cursor Keys) mode is active.
    pub fn application_cursor_keys(&self) -> bool {
        self.application_cursor_keys
    }

    /// Drain any pending terminal query responses (e.g., DSR/DA) to send back over UART.
    pub fn drain_responses(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_responses)
    }

    /// Resize both primary and alternate screen grids to match the GUI viewport.
    pub fn resize(&mut self, new_rows: usize, new_cols: usize) {
        let new_rows = new_rows.clamp(MIN_TERM_ROWS, MAX_TERM_ROWS);
        let new_cols = new_cols.clamp(MIN_TERM_COLS, MAX_TERM_COLS);
        if (new_rows, new_cols) == (self.primary.rows, self.primary.cols) {
            return;
        }
        let evicted = self
            .primary
            .resize(new_rows, new_cols, Some(&mut self.lines));
        self.record_scrollback_evictions(evicted);
        self.alternate.resize(new_rows, new_cols, None);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Clear all scrollback lines, screen grids, selection, and ANSI parser state.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.primary.reset();
        self.alternate.reset();
        self.in_alt_screen = false;
        self.fg_color = TERMINAL_FG;
        self.bg_color = egui::Color32::TRANSPARENT;
        self.bold = false;
        self.dim = false;
        self.underline = false;
        self.inverse = false;
        self.origin_mode = false;
        self.auto_wrap = true;
        self.cursor_visible = true;
        self.application_cursor_keys = false;
        self.g0_dec_graphics = false;
        self.ansi_state = AnsiState::Normal;
        self.csi_params.clear();
        self.selection = None;
        self.utf8_pending.clear();
        self.pending_responses.clear();
        self.evicted_lines = 0;
        self.visual_rows_cache.valid = false;
        self.max_row_len_cache = None;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Feed incoming serial bytes into the terminal stream emulator,
    /// preserving multi-byte UTF-8 sequences split across UART read boundaries.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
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

    /// Current horizontal cursor column on the active screen.
    #[allow(dead_code)]
    pub fn cursor_col(&self) -> usize {
        self.active_screen().cursor_col
    }

    /// Current vertical cursor row on the active screen (0-indexed).
    #[allow(dead_code)]
    pub fn cursor_row(&self) -> usize {
        self.active_screen().cursor_row
    }

    fn active_screen(&self) -> &ScreenGrid {
        if self.in_alt_screen {
            &self.alternate
        } else {
            &self.primary
        }
    }

    fn active_screen_mut(&mut self) -> &mut ScreenGrid {
        if self.in_alt_screen {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    fn scrollback_offset(&self) -> usize {
        if self.in_alt_screen {
            0
        } else {
            self.lines.len()
        }
    }

    /// Total number of displayable lines (scrollback + active screen rows).
    pub fn line_count(&self) -> usize {
        if self.in_alt_screen {
            self.alternate.rows
        } else {
            self.lines.len() + self.primary.visible_row_count()
        }
    }

    /// Number of character cells on row `row`.
    pub fn row_len(&self, row: usize) -> usize {
        let sb_len = self.scrollback_offset();
        if row < sb_len {
            self.lines[row].char_len
        } else {
            let screen_row = row - sb_len;
            self.active_screen()
                .cells
                .get(screen_row)
                .map_or(0, |r| row_trimmed_len(r))
        }
    }

    /// Display length of row `row`, including the active cursor cell if visible on that row.
    pub fn row_display_len(&self, row: usize, show_cursor: bool) -> usize {
        let trimmed = self.row_len(row);
        let sb_len = self.scrollback_offset();
        if row >= sb_len && show_cursor && self.cursor_visible {
            let s = self.active_screen();
            if (row - sb_len) == s.cursor_row {
                let max_col = if s.preserve_long_lines {
                    MAX_LINE_COLS.saturating_sub(1)
                } else {
                    s.cols.saturating_sub(1)
                };
                return trimmed.max(s.cursor_col.min(max_col) + 1);
            }
        }
        trimmed
    }

    /// Maximum character width across all scrollback and visible screen rows.
    pub fn max_row_len(&self) -> usize {
        let total = self.line_count();
        let mut max_len = 0usize;
        for row in 0..total {
            max_len = max_len.max(self.row_len(row));
        }
        max_len
    }

    /// O(1) cached maximum character width across all scrollback and visible screen rows.
    pub fn max_row_len_cached(&mut self) -> usize {
        if let Some((rev, len)) = self.max_row_len_cache {
            if rev == self.revision {
                return len;
            }
        }
        let len = self.max_row_len();
        self.max_row_len_cache = Some((self.revision, len));
        len
    }

    /// O(1) fast check for whether any non-whitespace terminal output exists.
    pub fn has_non_empty_content(&self) -> bool {
        if self.in_alt_screen || !self.lines.is_empty() {
            return true;
        }
        let visible = self.primary.visible_row_count();
        if visible > 1 {
            return true;
        }
        self.primary
            .cells
            .first()
            .is_some_and(|row| row.iter().any(|c| !c.ch.is_whitespace()))
    }

    /// Cached visual row slices (recomputed only when `revision`, `view_cols`, `wrap`, or
    /// `show_cursor` changes). Returns a cheap `Arc` handle so 60 FPS rendering does zero
    /// per-frame allocation or copying.
    pub fn visual_rows_cached(
        &mut self,
        view_cols: usize,
        wrap: bool,
        show_cursor: bool,
    ) -> Arc<[VisualRowSlice]> {
        let effective_wrap = wrap && !self.in_alt_screen;
        if self.visual_rows_cache.valid
            && self.visual_rows_cache.revision == self.revision
            && self.visual_rows_cache.view_cols == view_cols
            && self.visual_rows_cache.wrap == effective_wrap
            && self.visual_rows_cache.show_cursor == show_cursor
        {
            return Arc::clone(&self.visual_rows_cache.rows);
        }
        let rows: Arc<[VisualRowSlice]> =
            Arc::from(self.build_visual_rows(view_cols, wrap, show_cursor));
        self.visual_rows_cache = VisualRowsCache {
            revision: self.revision,
            view_cols,
            wrap: effective_wrap,
            show_cursor,
            valid: true,
            rows: Arc::clone(&rows),
        };
        rows
    }

    /// Build visual row slices for either soft-wrapped display (`wrap == true`) or
    /// 1-to-1 unwrapped horizontal-scroll display (`wrap == false` or `in_alt_screen`).
    pub fn build_visual_rows(
        &self,
        view_cols: usize,
        wrap: bool,
        show_cursor: bool,
    ) -> Vec<VisualRowSlice> {
        let total = self.line_count().max(1);
        let effective_wrap = wrap && !self.in_alt_screen;
        let cols = view_cols.max(1);
        let mut out = Vec::with_capacity(total);

        if !effective_wrap {
            for r in 0..total {
                out.push(VisualRowSlice {
                    logical_row: r,
                    col_start: 0,
                    col_end: self.row_display_len(r, show_cursor),
                    is_continuation: false,
                });
            }
            return out;
        }

        for r in 0..total {
            let len = self.row_display_len(r, show_cursor);
            if len <= cols {
                out.push(VisualRowSlice {
                    logical_row: r,
                    col_start: 0,
                    col_end: len,
                    is_continuation: false,
                });
            } else {
                let mut start = 0usize;
                while start < len {
                    let end = (start + cols).min(len);
                    out.push(VisualRowSlice {
                        logical_row: r,
                        col_start: start,
                        col_end: end,
                        is_continuation: start > 0,
                    });
                    start = end;
                }
            }
        }
        out
    }

    /// Set the active character-level selection range.
    pub fn set_selection(&mut self, anchor: TermPos, head: TermPos) {
        self.selection = Some(TerminalSelection {
            anchor,
            head,
            granularity: SelectionGranularity::Char,
        });
    }

    /// Return the current selection state, if any.
    pub fn selection(&self) -> Option<TerminalSelection> {
        self.selection
    }

    /// Clear any active text selection.
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Returns true if a non-empty text selection exists.
    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| !s.is_empty())
    }

    /// Select all text across scrollback and active screen.
    pub fn select_all(&mut self) {
        let last_row = self.line_count().saturating_sub(1);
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
                granularity: SelectionGranularity::Char,
            });
        }
    }

    /// Select an entire row by index.
    pub fn select_line(&mut self, row: usize) {
        self.set_line_selection(row, row);
    }

    /// Select a range of complete logical lines between `anchor_row` and `head_row` (inclusive).
    pub fn set_line_selection(&mut self, anchor_row: usize, head_row: usize) {
        let max_row = self.line_count().saturating_sub(1);
        let a_row = anchor_row.min(max_row);
        let h_row = head_row.min(max_row);
        let (anchor, head) = if h_row >= a_row {
            (
                TermPos { row: a_row, col: 0 },
                TermPos {
                    row: h_row,
                    col: self.row_len(h_row),
                },
            )
        } else {
            (
                TermPos {
                    row: a_row,
                    col: self.row_len(a_row),
                },
                TermPos { row: h_row, col: 0 },
            )
        };
        self.selection = Some(TerminalSelection {
            anchor,
            head,
            granularity: SelectionGranularity::Line,
        });
    }

    /// Select the smart data cluster / word token around `pos`
    /// (separating identifiers, numbers/floats/IPs, device paths, whitespace, and punctuation/JSON delimiters).
    pub fn select_word_at(&mut self, pos: TermPos) {
        let row = pos.row.min(self.line_count().saturating_sub(1));
        let chars = self.row_chars(row);
        if chars.is_empty() {
            self.selection = None;
            return;
        }
        let col = pos.col.min(chars.len().saturating_sub(1));
        let (start, end) = word_range_in_chars(&chars, col);
        self.selection = Some(TerminalSelection {
            anchor: TermPos { row, col: start },
            head: TermPos { row, col: end },
            granularity: SelectionGranularity::Word,
        });
    }

    /// Select whole word/data clusters between `anchor_pos` and `head_pos` (double-click & drag).
    pub fn set_word_selection(&mut self, anchor_pos: TermPos, head_pos: TermPos) {
        let max_row = self.line_count().saturating_sub(1);
        let a_row = anchor_pos.row.min(max_row);
        let h_row = head_pos.row.min(max_row);
        let (a_start, a_end) = self.word_span_for_drag(a_row, anchor_pos.col);
        let (h_start, h_end) = self.word_span_for_drag(h_row, head_pos.col);

        let a_begin = TermPos {
            row: a_row,
            col: a_start,
        };
        let a_finish = TermPos {
            row: a_row,
            col: a_end,
        };
        let h_begin = TermPos {
            row: h_row,
            col: h_start,
        };
        let h_finish = TermPos {
            row: h_row,
            col: h_end,
        };

        let start = a_begin.min(h_begin);
        let end = a_finish.max(h_finish);
        let (anchor, head) = if h_begin < a_begin {
            (end, start)
        } else {
            (start, end)
        };
        if anchor == head {
            self.selection = None;
        } else {
            self.selection = Some(TerminalSelection {
                anchor,
                head,
                granularity: SelectionGranularity::Word,
            });
        }
    }

    fn word_span_for_drag(&self, row: usize, col: usize) -> (usize, usize) {
        let chars = self.row_chars(row);
        if chars.is_empty() {
            (0, 0)
        } else if col >= chars.len() {
            (chars.len(), chars.len())
        } else {
            word_range_in_chars(&chars, col)
        }
    }

    /// Determine whether a rendered visual row slice should paint a trailing newline or full-row highlight.
    pub fn slice_trailing_selection_fill(
        &self,
        slice: VisualRowSlice,
        show_cursor: bool,
    ) -> TrailingSelectionFill {
        let Some(sel) = self.selection else {
            return TrailingSelectionFill::None;
        };
        if sel.is_empty() {
            return TrailingSelectionFill::None;
        }
        let (start, end) = sel.ordered();
        let row = slice.logical_row;
        if row < start.row || row > end.row {
            return TrailingSelectionFill::None;
        }
        if sel.granularity == SelectionGranularity::Line {
            return TrailingSelectionFill::FullRow;
        }
        let full_len = self.row_display_len(row, show_cursor);
        let is_last_slice = slice.col_end >= full_len;
        if row < end.row && is_last_slice {
            TrailingSelectionFill::NewlineCell
        } else {
            TrailingSelectionFill::None
        }
    }

    /// Extract the currently selected text, or `None` if nothing is selected.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        let max_row = self.line_count().saturating_sub(1);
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

    /// Extract plain text across scrollback and active screen (for Copy All and tests).
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        let total = self.line_count();
        for row in 0..total {
            if row > 0 {
                out.push('\n');
            }
            for ch in self.row_chars(row) {
                out.push(ch);
            }
        }
        out
    }

    /// Find all non-overlapping occurrences of `query` across scrollback and the active screen.
    pub fn find_matches(&self, query: &str, case_sensitive: bool) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let query_chars: Vec<char> = query.chars().collect();
        let query_is_ascii = query.is_ascii();
        let query_lower_chars: Vec<char> = if !case_sensitive && !query_is_ascii {
            query.to_lowercase().chars().collect()
        } else {
            Vec::new()
        };

        let mut matches = Vec::new();
        let total = self.line_count();
        for row in 0..total {
            let chars = self.row_chars(row);
            find_matches_in_row(
                row,
                &chars,
                &query_chars,
                case_sensitive,
                query_is_ascii,
                &query_lower_chars,
                &mut matches,
            );
        }
        matches
    }

    /// Build a monospace `LayoutJob` for an entire logical row `row`, applying selection highlight and active cursor.
    #[allow(dead_code)]
    pub fn build_row_layout_job(
        &self,
        row: usize,
        font_id: &egui::FontId,
        show_cursor: bool,
    ) -> egui::text::LayoutJob {
        let slice = VisualRowSlice {
            logical_row: row,
            col_start: 0,
            col_end: self.row_display_len(row, show_cursor),
            is_continuation: false,
        };
        self.build_visual_row_layout_job(slice, font_id, show_cursor)
    }

    /// Build a monospace `LayoutJob` for a visual row slice (`col_start..col_end` of `logical_row`),
    /// applying ANSI styling, selection highlight, and active cursor highlight.
    #[allow(dead_code)]
    pub fn build_visual_row_layout_job(
        &self,
        slice: VisualRowSlice,
        font_id: &egui::FontId,
        show_cursor: bool,
    ) -> egui::text::LayoutJob {
        self.build_visual_row_layout_job_with_search(slice, font_id, show_cursor, None)
    }

    /// Build a monospace `LayoutJob` for a visual row slice (`col_start..col_end` of `logical_row`),
    /// applying ANSI styling, optional search match highlighting, selection highlight, and active cursor.
    pub fn build_visual_row_layout_job_with_search(
        &self,
        slice: VisualRowSlice,
        font_id: &egui::FontId,
        show_cursor: bool,
        search: Option<SearchHighlight<'_>>,
    ) -> egui::text::LayoutJob {
        let mut job = egui::text::LayoutJob::default();
        let row = slice.logical_row;
        let sb_len = self.scrollback_offset();

        let is_cursor_row = if row >= sb_len && show_cursor && self.cursor_visible {
            (row - sb_len) == self.active_screen().cursor_row
        } else {
            false
        };

        let cursor_col = if is_cursor_row {
            let s = self.active_screen();
            let max_col = if s.preserve_long_lines {
                MAX_LINE_COLS.saturating_sub(1)
            } else {
                s.cols.saturating_sub(1)
            };
            Some(s.cursor_col.min(max_col))
        } else {
            None
        };

        let screen_row_slice: Option<&[TermCell]> = if row >= sb_len {
            self.active_screen()
                .cells
                .get(row - sb_len)
                .map(|v| v.as_slice())
        } else {
            None
        };

        let trimmed_len = if row < sb_len {
            self.lines[row].char_len
        } else {
            screen_row_slice.map_or(0, row_trimmed_len)
        };
        let full_display_len = match cursor_col {
            Some(c) => trimmed_len.max(c + 1),
            None => trimmed_len,
        };
        let sel_range = self.selection_cols_for_row(row, trimmed_len, full_display_len);
        let col_start = slice.col_start.min(full_display_len);
        let col_end = slice.col_end.min(full_display_len);

        if col_start >= col_end {
            return job;
        }

        // For scrollback rows, materialize ONLY the visible `[col_start..col_end)` window
        // (typically ~80-160 chars) instead of expanding an entire 8192-char line.
        let scrollback_window: Vec<TermCell> = if row < sb_len {
            let mut cells = Vec::with_capacity(col_end - col_start);
            let mut cur_col = 0usize;
            for span in &self.lines[row].spans {
                if cur_col >= col_end {
                    break;
                }
                for ch in span.text.chars() {
                    if cur_col >= col_end {
                        break;
                    }
                    if cur_col >= col_start {
                        cells.push(TermCell {
                            ch,
                            fg: span.fg,
                            bg: span.bg,
                            bold: false,
                            dim: false,
                            underline: span.underline,
                            inverse: false,
                        });
                    }
                    cur_col += 1;
                }
            }
            cells
        } else {
            Vec::new()
        };

        let active_match_idx = search.and_then(|s| s.active_match);
        let (row_match_slice, row_match_base): (&[SearchMatch], usize) = match search {
            Some(hl) if !hl.matches.is_empty() => {
                let start = hl.matches.partition_point(|m| m.row < row);
                let mut end = start;
                while end < hl.matches.len() && hl.matches[end].row == row {
                    end += 1;
                }
                (&hl.matches[start..end], start)
            }
            _ => (&[], 0),
        };
        let mut match_cursor = 0usize;
        while match_cursor < row_match_slice.len()
            && row_match_slice[match_cursor].col_end <= col_start
        {
            match_cursor += 1;
        }

        let mut run_text = String::with_capacity(col_end - col_start);
        let mut run_fg = TERMINAL_FG;
        let mut run_bg = egui::Color32::TRANSPARENT;
        let mut run_underline = false;

        for col in col_start..col_end {
            while match_cursor < row_match_slice.len()
                && row_match_slice[match_cursor].col_end <= col
            {
                match_cursor += 1;
            }
            let search_state = row_match_slice.get(match_cursor).and_then(|m| {
                if col >= m.col_start && col < m.col_end {
                    Some(active_match_idx == Some(row_match_base + match_cursor))
                } else {
                    None
                }
            });

            let cell = if let Some(s_row) = screen_row_slice {
                s_row.get(col).copied().unwrap_or_default()
            } else {
                scrollback_window
                    .get(col - col_start)
                    .copied()
                    .unwrap_or_default()
            };
            let (base_fg, base_bg) = cell.effective_colors();
            let is_cursor = cursor_col == Some(col);
            let is_selected = sel_range.is_some_and(|(s, e)| col >= s && col < e);

            let (fg, bg) = if is_cursor {
                (CURSOR_FG, CURSOR_BG)
            } else if is_selected {
                (base_fg, SELECTION_BG)
            } else if search_state == Some(true) {
                (SEARCH_ACTIVE_FG, SEARCH_ACTIVE_BG)
            } else if search_state == Some(false) {
                (SEARCH_MATCH_FG, SEARCH_MATCH_BG)
            } else {
                (base_fg, base_bg)
            };
            let ul = cell.underline && !is_cursor;

            if !run_text.is_empty() && (fg != run_fg || bg != run_bg || ul != run_underline) {
                job.append(
                    &run_text,
                    0.0,
                    egui::TextFormat {
                        font_id: font_id.clone(),
                        color: run_fg,
                        background: run_bg,
                        underline: if run_underline {
                            egui::Stroke::new(1.0_f32, run_fg)
                        } else {
                            egui::Stroke::NONE
                        },
                        ..Default::default()
                    },
                );
                run_text.clear();
            }
            if run_text.is_empty() {
                run_fg = fg;
                run_bg = bg;
                run_underline = ul;
            }
            run_text.push(cell.ch);
        }

        if !run_text.is_empty() {
            job.append(
                &run_text,
                0.0,
                egui::TextFormat {
                    font_id: font_id.clone(),
                    color: run_fg,
                    background: run_bg,
                    underline: if run_underline {
                        egui::Stroke::new(1.0_f32, run_fg)
                    } else {
                        egui::Stroke::NONE
                    },
                    ..Default::default()
                },
            );
        }

        job
    }

    fn row_chars(&self, row: usize) -> Vec<char> {
        let sb_len = self.scrollback_offset();
        if row < sb_len {
            self.lines[row]
                .spans
                .iter()
                .flat_map(|s| s.text.chars())
                .collect()
        } else {
            let screen_row = row - sb_len;
            if let Some(r) = self.active_screen().cells.get(screen_row) {
                let len = row_trimmed_len(r);
                r[..len].iter().map(|c| c.ch).collect()
            } else {
                Vec::new()
            }
        }
    }

    fn selection_cols_for_row(
        &self,
        row: usize,
        line_len: usize,
        display_len: usize,
    ) -> Option<(usize, usize)> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        if row < start.row || row > end.row {
            return None;
        }
        if sel.granularity == SelectionGranularity::Line {
            return Some((0, display_len));
        }
        let from = if row == start.row {
            start.col.min(line_len)
        } else {
            0
        };
        let to = if row == end.row {
            end.col.min(line_len)
        } else {
            display_len
        };
        Some((from, to))
    }

    fn line_feed(&mut self) {
        let bg = self.bg_color;
        let in_alt = self.in_alt_screen;
        if in_alt {
            let screen = &mut self.alternate;
            screen.pending_wrap = false;
            if screen.cursor_row == screen.scroll_bottom {
                screen.scroll_up_region(1, bg, None);
            } else if screen.cursor_row + 1 < screen.rows {
                screen.cursor_row += 1;
            }
        } else {
            let screen = &mut self.primary;
            screen.pending_wrap = false;
            if screen.cursor_row == screen.scroll_bottom {
                let evicted = screen.scroll_up_region(1, bg, Some(&mut self.lines));
                self.record_scrollback_evictions(evicted);
            } else if screen.cursor_row + 1 < screen.rows {
                screen.cursor_row += 1;
            }
        }
    }

    fn reverse_index(&mut self) {
        let bg = self.bg_color;
        let screen = self.active_screen_mut();
        screen.pending_wrap = false;
        if screen.cursor_row == screen.scroll_top {
            screen.scroll_down_region(1, bg);
        } else {
            screen.cursor_row = screen.cursor_row.saturating_sub(1);
        }
    }

    fn write_printable(&mut self, raw_ch: char) {
        let ch = if self.g0_dec_graphics {
            map_dec_special_graphics(raw_ch)
        } else {
            raw_ch
        };
        let cell = TermCell {
            ch,
            fg: self.fg_color,
            bg: self.bg_color,
            bold: self.bold,
            dim: self.dim,
            underline: self.underline,
            inverse: self.inverse,
        };

        let auto_wrap = self.auto_wrap;
        let needs_wrap = {
            let s = self.active_screen();
            s.pending_wrap && auto_wrap
        };
        if needs_wrap {
            self.active_screen_mut().cursor_col = 0;
            self.line_feed();
        }

        let screen = self.active_screen_mut();
        let row = screen.cursor_row.min(screen.rows.saturating_sub(1));
        let col_limit = if screen.preserve_long_lines {
            MAX_LINE_COLS
        } else {
            screen.cols
        };
        let col = screen.cursor_col.min(col_limit.saturating_sub(1));
        if col >= screen.cells[row].len() {
            screen.cells[row].resize(col + 1, TermCell::default());
        }
        screen.cells[row][col] = cell;

        if col + 1 < col_limit {
            screen.cursor_col = col + 1;
            screen.pending_wrap = false;
        } else {
            screen.cursor_col = col_limit.saturating_sub(1);
            screen.pending_wrap = auto_wrap;
        }
    }

    fn save_cursor(&mut self) {
        let saved = {
            let s = self.active_screen();
            SavedCursor {
                row: s.cursor_row,
                col: s.cursor_col,
                fg_color: self.fg_color,
                bg_color: self.bg_color,
                bold: self.bold,
                dim: self.dim,
                underline: self.underline,
                inverse: self.inverse,
                origin_mode: self.origin_mode,
                auto_wrap: self.auto_wrap,
                g0_dec_graphics: self.g0_dec_graphics,
            }
        };
        self.active_screen_mut().saved_cursor = Some(saved);
    }

    fn restore_cursor(&mut self) {
        if let Some(saved) = self.active_screen().saved_cursor {
            let s = self.active_screen_mut();
            s.cursor_row = saved.row.min(s.rows.saturating_sub(1));
            s.cursor_col = saved.col.min(s.cols.saturating_sub(1));
            s.pending_wrap = false;
            self.fg_color = saved.fg_color;
            self.bg_color = saved.bg_color;
            self.bold = saved.bold;
            self.dim = saved.dim;
            self.underline = saved.underline;
            self.inverse = saved.inverse;
            self.origin_mode = saved.origin_mode;
            self.auto_wrap = saved.auto_wrap;
            self.g0_dec_graphics = saved.g0_dec_graphics;
        }
    }

    fn enter_alt_screen(&mut self, save_cursor: bool) {
        if save_cursor {
            self.save_cursor();
        }
        if !self.in_alt_screen {
            self.in_alt_screen = true;
            self.alternate.reset();
            self.selection = None;
        }
    }

    fn exit_alt_screen(&mut self, restore_cursor: bool) {
        if self.in_alt_screen {
            self.in_alt_screen = false;
            self.selection = None;
        }
        if restore_cursor {
            self.restore_cursor();
        }
    }

    fn process_char(&mut self, ch: char) {
        let state = std::mem::replace(&mut self.ansi_state, AnsiState::Normal);
        match state {
            AnsiState::Normal => match ch {
                '\x1b' => self.ansi_state = AnsiState::Escape,
                '\r' => {
                    let s = self.active_screen_mut();
                    s.cursor_col = 0;
                    s.pending_wrap = false;
                }
                '\n' | '\x0b' | '\x0c' => self.line_feed(),
                '\x08' => {
                    let s = self.active_screen_mut();
                    s.cursor_col = s.cursor_col.saturating_sub(1);
                    s.pending_wrap = false;
                }
                '\t' => {
                    let s = self.active_screen_mut();
                    let next_tab = ((s.cursor_col / 8) + 1) * 8;
                    let max_col = if s.preserve_long_lines {
                        MAX_LINE_COLS.saturating_sub(1)
                    } else {
                        s.cols.saturating_sub(1)
                    };
                    s.cursor_col = next_tab.min(max_col);
                    s.pending_wrap = false;
                }
                '\x07' | '\x7f' => {}
                c if c.is_control() => {}
                c => self.write_printable(c),
            },
            AnsiState::Escape => match ch {
                '[' => {
                    self.csi_params.clear();
                    self.ansi_state = AnsiState::Csi;
                }
                ']' => self.ansi_state = AnsiState::Osc,
                'P' | '^' | '_' | 'X' => self.ansi_state = AnsiState::StringSeq,
                '(' | ')' | '*' | '+' => self.ansi_state = AnsiState::EscCharset,
                '7' => self.save_cursor(),
                '8' => self.restore_cursor(),
                'D' => self.line_feed(),
                'E' => {
                    self.active_screen_mut().cursor_col = 0;
                    self.line_feed();
                }
                'M' => self.reverse_index(),
                'c' => self.clear(),
                _ => {}
            },
            AnsiState::EscCharset => {
                // Only track G0 designation (`0` = DEC Special Graphics, `B` = ASCII)
                if ch == '0' {
                    self.g0_dec_graphics = true;
                } else if ch == 'B' {
                    self.g0_dec_graphics = false;
                }
                self.ansi_state = AnsiState::Normal;
            }
            AnsiState::Csi => {
                if ch == '\x1b' {
                    self.csi_params.clear();
                    self.ansi_state = AnsiState::Escape;
                } else if ('@'..='~').contains(&ch) {
                    let mut params = [0u8; MAX_CSI_PARAM_BYTES];
                    let len = self.csi_params.len().min(MAX_CSI_PARAM_BYTES);
                    params[..len].copy_from_slice(&self.csi_params[..len]);
                    self.csi_params.clear();
                    self.execute_csi(&params[..len], ch);
                    self.ansi_state = AnsiState::Normal;
                } else if self.csi_params.len() < MAX_CSI_PARAM_BYTES && ch.is_ascii() {
                    self.csi_params.push(ch as u8);
                    self.ansi_state = AnsiState::Csi;
                } else {
                    self.csi_params.clear();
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
            AnsiState::StringSeq => match ch {
                '\x07' => self.ansi_state = AnsiState::Normal,
                '\x1b' => self.ansi_state = AnsiState::StringSeqEsc,
                _ => self.ansi_state = AnsiState::StringSeq,
            },
            AnsiState::StringSeqEsc => {
                if ch == '\\' {
                    self.ansi_state = AnsiState::Normal;
                } else {
                    self.ansi_state = AnsiState::StringSeq;
                }
            }
        }
    }

    fn execute_csi(&mut self, params: &[u8], final_byte: char) {
        let raw = String::from_utf8_lossy(params);
        let is_private_q = raw.starts_with('?');
        let is_private_gt = raw.starts_with('>');
        let cleaned = raw.trim_start_matches(['?', '>', '<', '=']);

        if is_private_gt {
            // Secondary DA (`CSI > c`) or similar: ignore cleanly.
            return;
        }

        if is_private_q {
            self.execute_dec_private(cleaned, final_byte);
            return;
        }

        let mut p0 = 0usize;
        let mut p1 = 0usize;
        if !cleaned.is_empty() {
            let mut parts = cleaned.split(';');
            if let Some(a) = parts.next() {
                p0 = a.parse::<usize>().unwrap_or(0);
            }
            if let Some(b) = parts.next() {
                p1 = b.parse::<usize>().unwrap_or(0);
            }
        }

        match final_byte {
            'm' => self.execute_sgr(cleaned),
            'A' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                let top_bound = if s.cursor_row >= s.scroll_top {
                    s.scroll_top
                } else {
                    0
                };
                s.cursor_row = s.cursor_row.saturating_sub(n).max(top_bound);
                s.pending_wrap = false;
            }
            'B' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                let bot_bound = if s.cursor_row <= s.scroll_bottom {
                    s.scroll_bottom
                } else {
                    s.rows.saturating_sub(1)
                };
                s.cursor_row = (s.cursor_row + n).min(bot_bound);
                s.pending_wrap = false;
            }
            'C' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                let max_col = if s.preserve_long_lines {
                    MAX_LINE_COLS.saturating_sub(1)
                } else {
                    s.cols.saturating_sub(1)
                };
                s.cursor_col = (s.cursor_col + n).min(max_col);
                s.pending_wrap = false;
            }
            'D' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                s.cursor_col = s.cursor_col.saturating_sub(n);
                s.pending_wrap = false;
            }
            'E' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                s.cursor_row = (s.cursor_row + n).min(s.rows.saturating_sub(1));
                s.cursor_col = 0;
                s.pending_wrap = false;
            }
            'F' => {
                let n = p0.max(1);
                let s = self.active_screen_mut();
                s.cursor_row = s.cursor_row.saturating_sub(n);
                s.cursor_col = 0;
                s.pending_wrap = false;
            }
            'G' | '`' => {
                let col = p0.max(1);
                let s = self.active_screen_mut();
                let max_col = if s.preserve_long_lines {
                    MAX_LINE_COLS.saturating_sub(1)
                } else {
                    s.cols.saturating_sub(1)
                };
                s.cursor_col = (col - 1).min(max_col);
                s.pending_wrap = false;
            }
            'd' => {
                let row = p0.max(1);
                let origin = self.origin_mode;
                let s = self.active_screen_mut();
                let target = if origin {
                    (s.scroll_top + row - 1).min(s.scroll_bottom)
                } else {
                    (row - 1).min(s.rows.saturating_sub(1))
                };
                s.cursor_row = target;
                s.pending_wrap = false;
            }
            'H' | 'f' => {
                let row = p0.max(1);
                let col = p1.max(1);
                let origin = self.origin_mode;
                let s = self.active_screen_mut();
                let target_row = if origin {
                    (s.scroll_top + row - 1).min(s.scroll_bottom)
                } else {
                    (row - 1).min(s.rows.saturating_sub(1))
                };
                let max_col = if s.preserve_long_lines {
                    MAX_LINE_COLS.saturating_sub(1)
                } else {
                    s.cols.saturating_sub(1)
                };
                s.cursor_row = target_row;
                s.cursor_col = (col - 1).min(max_col);
                s.pending_wrap = false;
            }
            'K' => {
                let bg = self.bg_color;
                let blank = TermCell::blank(bg);
                let s = self.active_screen_mut();
                let r = s.cursor_row.min(s.rows.saturating_sub(1));
                let row = &mut s.cells[r];
                let len = row.len();
                let c = s.cursor_col.min(len.saturating_sub(1));
                match p0 {
                    0 => {
                        if s.cursor_col < len {
                            row[s.cursor_col..].fill(blank);
                        }
                    }
                    1 => {
                        if len > 0 {
                            row[..=c].fill(blank);
                        }
                    }
                    2 => row.fill(blank),
                    _ => {}
                }
                s.pending_wrap = false;
            }
            'J' => {
                let bg = self.bg_color;
                let blank = TermCell::blank(bg);
                let in_alt = self.in_alt_screen;
                if p0 == 3 && !in_alt {
                    self.lines.clear();
                    self.selection = None;
                }
                let s = self.active_screen_mut();
                let r = s.cursor_row.min(s.rows.saturating_sub(1));
                match p0 {
                    0 => {
                        let len = s.cells[r].len();
                        if s.cursor_col < len {
                            s.cells[r][s.cursor_col..].fill(blank);
                        }
                        for row in (r + 1)..s.rows {
                            s.cells[row].fill(blank);
                        }
                    }
                    1 => {
                        for row in s.cells.iter_mut().take(r) {
                            row.fill(blank);
                        }
                        let len = s.cells[r].len();
                        if len > 0 {
                            let c = s.cursor_col.min(len.saturating_sub(1));
                            s.cells[r][..=c].fill(blank);
                        }
                    }
                    2 | 3 => {
                        s.clear_all(bg);
                    }
                    _ => {}
                }
                s.pending_wrap = false;
            }
            'L' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let s = self.active_screen_mut();
                if s.cursor_row >= s.scroll_top && s.cursor_row <= s.scroll_bottom {
                    let count = n.min(s.scroll_bottom - s.cursor_row + 1);
                    for _ in 0..count {
                        s.cells.remove(s.scroll_bottom);
                        s.cells
                            .insert(s.cursor_row, vec![TermCell::blank(bg); s.cols]);
                    }
                }
                s.cursor_col = 0;
                s.pending_wrap = false;
            }
            'M' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let s = self.active_screen_mut();
                if s.cursor_row >= s.scroll_top && s.cursor_row <= s.scroll_bottom {
                    let count = n.min(s.scroll_bottom - s.cursor_row + 1);
                    for _ in 0..count {
                        s.cells.remove(s.cursor_row);
                        s.cells
                            .insert(s.scroll_bottom, vec![TermCell::blank(bg); s.cols]);
                    }
                }
                s.cursor_col = 0;
                s.pending_wrap = false;
            }
            '@' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let blank = TermCell::blank(bg);
                let s = self.active_screen_mut();
                let r = s.cursor_row.min(s.rows.saturating_sub(1));
                let row = &mut s.cells[r];
                let len = row.len();
                if s.cursor_col < len {
                    let c = s.cursor_col;
                    let count = n.min(len - c);
                    row.copy_within(c..(len - count), c + count);
                    row[c..(c + count)].fill(blank);
                }
                s.pending_wrap = false;
            }
            'P' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let blank = TermCell::blank(bg);
                let s = self.active_screen_mut();
                let r = s.cursor_row.min(s.rows.saturating_sub(1));
                let row = &mut s.cells[r];
                let len = row.len();
                if s.cursor_col < len {
                    let c = s.cursor_col;
                    let count = n.min(len - c);
                    row.copy_within((c + count)..len, c);
                    row[(len - count)..].fill(blank);
                }
                s.pending_wrap = false;
            }
            'X' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let blank = TermCell::blank(bg);
                let s = self.active_screen_mut();
                let r = s.cursor_row.min(s.rows.saturating_sub(1));
                let row = &mut s.cells[r];
                let len = row.len();
                if s.cursor_col < len {
                    let c = s.cursor_col;
                    let end = (c + n).min(len);
                    row[c..end].fill(blank);
                }
                s.pending_wrap = false;
            }
            'S' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                let in_alt = self.in_alt_screen;
                if in_alt {
                    self.alternate.scroll_up_region(n, bg, None);
                } else {
                    let evicted = self.primary.scroll_up_region(n, bg, Some(&mut self.lines));
                    self.record_scrollback_evictions(evicted);
                }
            }
            'T' => {
                let n = p0.max(1);
                let bg = self.bg_color;
                self.active_screen_mut().scroll_down_region(n, bg);
            }
            'r' => {
                let origin = self.origin_mode;
                let s = self.active_screen_mut();
                let top = if p0 == 0 { 1 } else { p0 };
                let bot = if p1 == 0 { s.rows } else { p1.min(s.rows) };
                if top < bot {
                    s.scroll_top = top - 1;
                    s.scroll_bottom = bot - 1;
                } else {
                    s.scroll_top = 0;
                    s.scroll_bottom = s.rows.saturating_sub(1);
                }
                s.cursor_row = if origin { s.scroll_top } else { 0 };
                s.cursor_col = 0;
                s.pending_wrap = false;
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'n' => match p0 {
                5 => self.push_response(b"\x1b[0n".to_vec()),
                6 => {
                    let s = self.active_screen();
                    let resp = format!("\x1b[{};{}R", s.cursor_row + 1, s.cursor_col + 1);
                    self.push_response(resp.into_bytes());
                }
                _ => {}
            },
            'c' if p0 == 0 => {
                self.push_response(b"\x1b[?1;2c".to_vec());
            }
            _ => {}
        }
    }

    fn execute_dec_private(&mut self, cleaned: &str, final_byte: char) {
        let enable = match final_byte {
            'h' => true,
            'l' => false,
            _ => return,
        };
        for part in cleaned.split(';') {
            let Ok(mode) = part.parse::<u16>() else {
                continue;
            };
            match mode {
                1 => self.application_cursor_keys = enable,
                6 => {
                    self.origin_mode = enable;
                    let s = self.active_screen_mut();
                    s.cursor_row = if enable { s.scroll_top } else { 0 };
                    s.cursor_col = 0;
                    s.pending_wrap = false;
                }
                7 => self.auto_wrap = enable,
                25 => self.cursor_visible = enable,
                47 | 1047 => {
                    if enable {
                        self.enter_alt_screen(false);
                    } else {
                        self.exit_alt_screen(false);
                    }
                }
                1049 => {
                    if enable {
                        self.enter_alt_screen(true);
                    } else {
                        self.exit_alt_screen(true);
                    }
                }
                _ => {}
            }
        }
    }

    fn push_response(&mut self, resp: Vec<u8>) {
        if self.pending_responses.len() < MAX_PENDING_RESPONSES {
            self.pending_responses.push(resp);
        }
    }

    fn execute_sgr(&mut self, cleaned: &str) {
        if cleaned.is_empty() {
            self.reset_sgr();
            return;
        }
        let mut parts = [0u16; 16];
        let mut count = 0usize;
        for p in cleaned.split([';', ':']) {
            if count >= parts.len() {
                break;
            }
            parts[count] = p.parse::<u16>().unwrap_or(0);
            count += 1;
        }
        let parts = &parts[..count];
        let mut i = 0;
        while i < parts.len() {
            match parts[i] {
                0 => self.reset_sgr(),
                1 => self.bold = true,
                2 => self.dim = true,
                4 => self.underline = true,
                7 => self.inverse = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                24 => self.underline = false,
                27 => self.inverse = false,
                30..=37 => self.fg_color = ansi_standard_color(parts[i] - 30, self.bold),
                38 => {
                    if let Some((color, consumed)) = parse_extended_color(&parts[i + 1..]) {
                        self.fg_color = color;
                        i += consumed;
                    }
                }
                39 => self.fg_color = TERMINAL_FG,
                40..=47 => self.bg_color = ansi_standard_color(parts[i] - 40, false),
                48 => {
                    if let Some((color, consumed)) = parse_extended_color(&parts[i + 1..]) {
                        self.bg_color = color;
                        i += consumed;
                    }
                }
                49 => self.bg_color = egui::Color32::TRANSPARENT,
                90..=97 => self.fg_color = ansi_standard_color(parts[i] - 90, true),
                100..=107 => self.bg_color = ansi_standard_color(parts[i] - 100, true),
                _ => {}
            }
            i += 1;
        }
    }

    fn reset_sgr(&mut self) {
        self.fg_color = TERMINAL_FG;
        self.bg_color = egui::Color32::TRANSPARENT;
        self.bold = false;
        self.dim = false;
        self.underline = false;
        self.inverse = false;
    }
}

fn parse_extended_color(rest: &[u16]) -> Option<(egui::Color32, usize)> {
    match rest.first().copied() {
        Some(5) => {
            let idx = *rest.get(1)? as u8;
            Some((xterm_256_color(idx), 2))
        }
        Some(2) => {
            // Handle both `38;2;R;G;B` and `38:2::R:G:B`
            if rest.len() >= 5 && rest[1] == 0 {
                let r = rest[2].min(255) as u8;
                let g = rest[3].min(255) as u8;
                let b = rest[4].min(255) as u8;
                Some((egui::Color32::from_rgb(r, g, b), 5))
            } else if rest.len() >= 4 {
                let r = rest[1].min(255) as u8;
                let g = rest[2].min(255) as u8;
                let b = rest[3].min(255) as u8;
                Some((egui::Color32::from_rgb(r, g, b), 4))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn dim_color(c: egui::Color32) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        (c.r() as u16 * 2 / 3) as u8,
        (c.g() as u16 * 2 / 3) as u8,
        (c.b() as u16 * 2 / 3) as u8,
        c.a(),
    )
}

fn map_dec_special_graphics(ch: char) -> char {
    match ch {
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'q' => '─',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'a' => '▒',
        '`' => '◆',
        '~' => '·',
        _ => ch,
    }
}

fn xterm_256_color(idx: u8) -> egui::Color32 {
    match idx {
        0..=7 => ansi_standard_color(idx as u16, false),
        8..=15 => ansi_standard_color((idx - 8) as u16, true),
        16..=231 => {
            let n = idx - 16;
            let r_idx = n / 36;
            let g_idx = (n / 6) % 6;
            let b_idx = n % 6;
            let lut = [0u8, 95, 135, 175, 215, 255];
            egui::Color32::from_rgb(
                lut[r_idx as usize],
                lut[g_idx as usize],
                lut[b_idx as usize],
            )
        }
        232..=255 => {
            let gray = 8 + (idx - 232) * 10;
            egui::Color32::from_rgb(gray, gray, gray)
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

fn find_matches_in_row(
    row: usize,
    chars: &[char],
    query_chars: &[char],
    case_sensitive: bool,
    query_is_ascii: bool,
    query_lower_chars: &[char],
    out: &mut Vec<SearchMatch>,
) {
    if query_chars.is_empty() || chars.is_empty() {
        return;
    }
    if case_sensitive || query_is_ascii {
        let qlen = query_chars.len();
        if chars.len() < qlen {
            return;
        }
        let mut col = 0;
        while col + qlen <= chars.len() {
            let matched = if case_sensitive {
                chars[col..col + qlen] == *query_chars
            } else {
                chars[col..col + qlen]
                    .iter()
                    .zip(query_chars.iter())
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
            };
            if matched {
                out.push(SearchMatch {
                    row,
                    col_start: col,
                    col_end: col + qlen,
                });
                col += qlen;
            } else {
                col += 1;
            }
        }
        return;
    }

    // Unicode case-insensitive matching preserving original character column spans.
    let qlen = query_lower_chars.len();
    if qlen == 0 {
        return;
    }
    let mut lowered: Vec<(char, usize)> = Vec::with_capacity(chars.len());
    for (orig_col, &ch) in chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lowered.push((lc, orig_col));
        }
    }
    if lowered.len() < qlen {
        return;
    }
    let mut i = 0;
    while i + qlen <= lowered.len() {
        let matched = lowered[i..i + qlen]
            .iter()
            .zip(query_lower_chars.iter())
            .all(|((lc, _), qc)| lc == qc);
        if matched {
            let col_start = lowered[i].1;
            let col_end = lowered[i + qlen - 1].1 + 1;
            out.push(SearchMatch {
                row,
                col_start,
                col_end,
            });
            i += qlen;
        } else {
            i += 1;
        }
    }
}

fn is_word_core(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_single_char_delimiter(ch: char) -> bool {
    matches!(
        ch,
        '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\'' | '`'
    )
}

fn is_data_cluster_char(chars: &[char], idx: usize) -> bool {
    let ch = chars[idx];
    if is_word_core(ch) {
        return true;
    }
    let prev = idx.checked_sub(1).and_then(|i| chars.get(i).copied());
    let next = chars.get(idx + 1).copied();
    match ch {
        // Decimal points, IPv4 octets, semantic versions, filenames (`25.4`, `192.168.1.42`, `v1.2.3`)
        '.' => prev.is_some_and(is_word_core) && next.is_some_and(is_word_core),
        // Hyphenated tokens (`esp32-s3`, `UTF-8`) and negative numbers (`-25.4`)
        '-' => {
            (prev.is_some_and(is_word_core) && next.is_some_and(is_word_core))
                || (!prev.is_some_and(is_word_core) && next.is_some_and(|c| c.is_ascii_digit()))
        }
        // Device and file paths (`/dev/ttyUSB0`, `/tmp/vport.sock`)
        '/' => {
            next.is_some_and(is_word_core)
                && match prev {
                    None => true,
                    Some(p) => {
                        is_word_core(p)
                            || p.is_whitespace()
                            || matches!(
                                p,
                                '=' | ':' | '"' | '\'' | '`' | '(' | '[' | '{' | '<' | ',' | ';'
                            )
                    }
                }
        }
        _ => false,
    }
}

/// Compute `[start..end)` character indices of the smart data token/cluster around `col`.
pub fn word_range_in_chars(chars: &[char], col: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let col = col.min(chars.len() - 1);
    let ch = chars[col];

    if ch.is_whitespace() {
        let mut start = col;
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let mut end = col + 1;
        while end < chars.len() && chars[end].is_whitespace() {
            end += 1;
        }
        return (start, end);
    }

    if is_single_char_delimiter(ch) {
        return (col, col + 1);
    }

    if is_data_cluster_char(chars, col) {
        let mut start = col;
        while start > 0 && is_data_cluster_char(chars, start - 1) {
            start -= 1;
        }
        let mut end = col + 1;
        while end < chars.len() && is_data_cluster_char(chars, end) {
            end += 1;
        }
        return (start, end);
    }

    // Contiguous operator / separator punctuation run (e.g. `==`, `->`, `::`)
    let is_other_punct = |idx: usize| {
        let c = chars[idx];
        !c.is_whitespace() && !is_single_char_delimiter(c) && !is_data_cluster_char(chars, idx)
    };
    let mut start = col;
    while start > 0 && is_other_punct(start - 1) {
        start -= 1;
    }
    let mut end = col + 1;
    while end < chars.len() && is_other_punct(end) {
        end += 1;
    }
    (start, end)
}

fn cells_to_spans(cells: &[TermCell]) -> Vec<TerminalSpan> {
    let mut spans: Vec<TerminalSpan> = Vec::new();
    for &cell in cells {
        let (fg, bg) = cell.effective_colors();
        let underline = cell.underline;
        if let Some(last) = spans.last_mut() {
            if last.fg == fg && last.bg == bg && last.underline == underline {
                last.text.push(cell.ch);
                continue;
            }
        }
        let mut text = String::new();
        text.push(cell.ch);
        spans.push(TerminalSpan {
            text,
            fg,
            bg,
            underline,
        });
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
#[cfg(test)]
pub fn encode_terminal_event(
    event: &egui::Event,
    current_modifiers: egui::Modifiers,
    line_ending: LineEnding,
) -> TerminalInputAction {
    encode_terminal_event_with_mode(event, current_modifiers, line_ending, false)
}

/// Encode an `egui::Event` into serial wire bytes, respecting DECCKM (`application_cursor_keys`).
pub fn encode_terminal_event_with_mode(
    event: &egui::Event,
    current_modifiers: egui::Modifiers,
    line_ending: LineEnding,
    application_cursor_keys: bool,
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
                egui::Key::ArrowUp => Some(if application_cursor_keys {
                    b"\x1bOA"
                } else {
                    b"\x1b[A"
                }),
                egui::Key::ArrowDown => Some(if application_cursor_keys {
                    b"\x1bOB"
                } else {
                    b"\x1b[B"
                }),
                egui::Key::ArrowRight => Some(if application_cursor_keys {
                    b"\x1bOC"
                } else {
                    b"\x1b[C"
                }),
                egui::Key::ArrowLeft => Some(if application_cursor_keys {
                    b"\x1bOD"
                } else {
                    b"\x1b[D"
                }),
                egui::Key::Home => Some(if application_cursor_keys {
                    b"\x1bOH"
                } else {
                    b"\x1b[H"
                }),
                egui::Key::End => Some(if application_cursor_keys {
                    b"\x1bOF"
                } else {
                    b"\x1b[F"
                }),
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
        assert_eq!(term.line_count(), 3);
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
        assert_eq!(term.primary.cells[0][0].fg, ansi_standard_color(2, false));

        // Erase to end of line
        term.push_bytes(b"abcdef\x1b[3D\x1b[K");
        assert_eq!(term.plain_text(), "OK\nabc");

        // Clear display + home (standard `clear` sequence)
        term.push_bytes(b"\x1b[H\x1b[2J\x1b[3Jprompt> ");
        assert_eq!(term.plain_text(), "prompt>");
        assert_eq!(term.cursor_col(), 8);
    }

    #[test]
    fn terminal_buffer_evicts_oldest_lines_at_capacity() {
        let mut term = TerminalBuffer::new();
        for i in 0..(MAX_TERMINAL_LINES + 50) {
            term.push_bytes(format!("row-{i}\r\n").as_bytes());
        }
        assert_eq!(term.lines.len(), MAX_TERMINAL_LINES);
        let first_line: String = term.lines[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        // 23 lines remain on the 24-row primary screen, so 50 - 23 = 27 were evicted.
        assert_eq!(first_line, "row-27");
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
        for i in 0..(MAX_TERMINAL_LINES + DEFAULT_TERM_ROWS - 1) {
            bounded.push_bytes(format!("L{i}\r\n").as_bytes());
        }
        assert_eq!(bounded.lines.len(), MAX_TERMINAL_LINES);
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

    #[test]
    fn alt_screen_preserves_primary_screen_and_cursor_for_vi_and_nano() {
        let mut term = TerminalBuffer::new();
        term.resize(10, 40);
        term.push_bytes(b"$ vi test.txt\r\n");
        let saved_row = term.cursor_row();
        let saved_col = term.cursor_col();

        // Enter alternate screen (vi/nano startup)
        term.push_bytes(b"\x1b[?1049h\x1b[H\x1b[2J");
        assert_eq!(term.line_count(), 10);
        term.push_bytes(b"\x1b[1;1Hline A\x1b[2;1H~\x1b[10;1H-- INSERT --");
        assert!(term.plain_text().contains("line A"));
        assert!(term.plain_text().contains("-- INSERT --"));

        // Exit alternate screen (vi/nano quit)
        term.push_bytes(b"\x1b[?1049l");
        assert_eq!(term.cursor_row(), saved_row);
        assert_eq!(term.cursor_col(), saved_col);
        assert_eq!(term.plain_text(), "$ vi test.txt\n");
    }

    #[test]
    fn scroll_region_reverse_index_and_line_edit_work_correctly() {
        let mut term = TerminalBuffer::new();
        term.resize(6, 20);
        // Header on row 1, footer on row 6, scroll region rows 2..=5
        term.push_bytes(b"\x1b[?1049h\x1b[1;1HHEADER\x1b[6;1HFOOTER\x1b[2;5r");
        term.push_bytes(b"\x1b[2;1Hr2\x1b[3;1Hr3\x1b[4;1Hr4\x1b[5;1Hr5");
        // Scroll down inside region via Reverse Index at top margin (row 2)
        term.push_bytes(b"\x1b[2;1H\x1bMtop_new");
        let text = term.plain_text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "HEADER");
        assert_eq!(lines[1], "top_new");
        assert_eq!(lines[2], "r2");
        assert_eq!(lines[5], "FOOTER");

        // Insert/delete chars on row 2
        term.push_bytes(b"\x1b[2;1H\x1b[2@XX\x1b[2;4H\x1b[1P");
        assert_eq!(
            term.row_chars(1).into_iter().collect::<String>(),
            "XXtp_new"
        );
    }

    #[test]
    fn pending_wrap_at_bottom_right_does_not_scroll_screen() {
        let mut term = TerminalBuffer::new();
        term.resize(5, 20);
        term.push_bytes(b"\x1b[?1049h\x1b[1;1HTOP\x1b[5;1H");
        // Write exact 20 chars on bottom row (row 5)
        term.push_bytes(b"12345678901234567890");
        let text = term.plain_text();
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows[0], "TOP");
        assert_eq!(rows[4], "12345678901234567890");
    }

    #[test]
    fn sgr_inverse_256color_dec_graphics_dsr_and_decckm() {
        let mut term = TerminalBuffer::new();
        term.resize(10, 40);
        // Reverse video + 256-color + box drawing
        term.push_bytes(b"\x1b[7mSTATUS\x1b[27m \x1b[38;5;196mRED\x1b[0m \x1b(0lq\x1b(B");
        assert_eq!(term.plain_text(), "STATUS RED ┌─");
        assert!(term.primary.cells[0][0].inverse);
        assert_eq!(term.primary.cells[0][0].effective_colors().1, TERMINAL_FG);

        // DSR cursor position query -> \x1b[row;colR
        term.push_bytes(b"\x1b[4;12H\x1b[6n");
        let resps = term.drain_responses();
        assert_eq!(resps, vec![b"\x1b[4;12R".to_vec()]);

        // DECCKM toggles arrow key encoding
        term.push_bytes(b"\x1b[?1h");
        assert!(term.application_cursor_keys());
        let up_ev = egui::Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(
            encode_terminal_event_with_mode(
                &up_ev,
                egui::Modifiers::NONE,
                LineEnding::Cr,
                term.application_cursor_keys(),
            ),
            TerminalInputAction::SendBytes(b"\x1bOA".to_vec())
        );
        term.push_bytes(b"\x1b[?1l");
        assert!(!term.application_cursor_keys());
    }

    #[test]
    fn long_lines_preserve_tail_across_resize_and_soft_wrap() {
        let mut term = TerminalBuffer::new();
        term.resize(10, 40);

        // Chip blasts a 250-char single line without newlines (e.g. long JSON / debug stream)
        let long_line: String = (0..250)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        term.push_bytes(long_line.as_bytes());
        assert_eq!(term.line_count(), 1);
        assert_eq!(term.row_len(0), 250);
        assert_eq!(term.max_row_len(), 250);
        assert_eq!(term.plain_text(), long_line);

        // Narrowing viewport must NOT truncate the trailing characters
        term.resize(10, 25);
        assert_eq!(term.row_len(0), 250);
        assert_eq!(term.plain_text(), long_line);

        // Visual soft-wrap splits 250 chars at 25 cols into 10 visual slices
        let wrapped = term.build_visual_rows(25, true, false);
        assert_eq!(wrapped.len(), 10);
        assert_eq!(wrapped[0].col_start, 0);
        assert_eq!(wrapped[0].col_end, 25);
        assert!(!wrapped[0].is_continuation);
        assert_eq!(wrapped[9].col_start, 225);
        assert_eq!(wrapped[9].col_end, 250);
        assert!(wrapped[9].is_continuation);

        // Unwrapped mode keeps 1 visual row covering the full 250 columns for horizontal scroll
        let unwrapped = term.build_visual_rows(25, false, false);
        assert_eq!(unwrapped.len(), 1);
        assert_eq!(unwrapped[0].col_start, 0);
        assert_eq!(unwrapped[0].col_end, 250);

        // LayoutJob for the trailing wrapped slice contains the exact tail characters
        let font_id = egui::FontId::monospace(13.5);
        let tail_job = term.build_visual_row_layout_job(wrapped[9], &font_id, false);
        assert_eq!(tail_job.text, &long_line[225..250]);

        // Triple-click line select copies the entire unbroken 250-char line
        term.select_line(0);
        assert_eq!(term.selected_text().as_deref(), Some(long_line.as_str()));

        // Streaming beyond MAX_LINE_COLS safely wraps to a new logical line without losing data
        let mut flood = TerminalBuffer::new();
        let over = "X".repeat(MAX_LINE_COLS + 10);
        flood.push_bytes(over.as_bytes());
        assert_eq!(flood.line_count(), 2);
        assert_eq!(flood.row_len(0), MAX_LINE_COLS);
        assert_eq!(flood.row_len(1), 10);
    }

    #[test]
    fn terminal_search_finds_matches_and_highlights_active_and_wrapped() {
        let mut term = TerminalBuffer::new();
        let rev0 = term.revision();
        term.push_bytes(
            "Boot ERROR: init\r\nerror again, Error!\r\naaaa\r\nTIẾNG VIỆT ok\r\n".as_bytes(),
        );
        assert!(term.revision() > rev0);

        // Empty query yields no matches
        assert!(term.find_matches("", false).is_empty());

        // Case-insensitive ASCII matches across rows
        let ci = term.find_matches("error", false);
        assert_eq!(
            ci,
            vec![
                SearchMatch {
                    row: 0,
                    col_start: 5,
                    col_end: 10,
                },
                SearchMatch {
                    row: 1,
                    col_start: 0,
                    col_end: 5,
                },
                SearchMatch {
                    row: 1,
                    col_start: 13,
                    col_end: 18,
                },
            ]
        );

        // Case-sensitive matching
        let cs = term.find_matches("ERROR", true);
        assert_eq!(
            cs,
            vec![SearchMatch {
                row: 0,
                col_start: 5,
                col_end: 10,
            }]
        );

        // Non-overlapping repeated pattern
        let non_overlap = term.find_matches("aa", false);
        assert_eq!(
            non_overlap,
            vec![
                SearchMatch {
                    row: 2,
                    col_start: 0,
                    col_end: 2,
                },
                SearchMatch {
                    row: 2,
                    col_start: 2,
                    col_end: 4,
                },
            ]
        );

        // Unicode case-insensitive match preserves character column offsets
        let vn = term.find_matches("việt", false);
        assert_eq!(
            vn,
            vec![SearchMatch {
                row: 3,
                col_start: 6,
                col_end: 10,
            }]
        );

        // Highlighting applies SEARCH_ACTIVE_BG to active match and SEARCH_MATCH_BG to others
        let font_id = egui::FontId::monospace(13.5);
        let hl = SearchHighlight {
            matches: &ci,
            active_match: Some(1),
        };
        let slice = VisualRowSlice {
            logical_row: 1,
            col_start: 0,
            col_end: term.row_len(1),
            is_continuation: false,
        };
        let job = term.build_visual_row_layout_job_with_search(slice, &font_id, false, Some(hl));
        assert!(job
            .sections
            .iter()
            .any(|s| s.format.background == SEARCH_ACTIVE_BG));
        assert!(job
            .sections
            .iter()
            .any(|s| s.format.background == SEARCH_MATCH_BG));

        // Clear bumps revision and removes matches
        let rev1 = term.revision();
        term.clear();
        assert!(term.revision() > rev1);
        assert!(term.find_matches("error", false).is_empty());
    }

    #[test]
    fn smart_word_and_line_selection_handles_json_paths_numbers_and_drag_spans() {
        let mut term = TerminalBuffer::new();
        let json_line = r#"{"device":"esp32-s3","ip":"192.168.1.42","temp":-25.4,"ok":true}"#;
        let log_line = "[12:34:56.789] [INFO] sensor_temp=25.4C, port=/dev/ttyUSB0; id=0x1A2B.";
        let vn_line = "Tiếng   Việt: dữ_liệu_01";
        term.push_bytes(format!("{json_line}\r\n{log_line}\r\n\r\n{vn_line}").as_bytes());

        let col_of = |line: &str, needle: &str| -> usize {
            let byte_idx = line.find(needle).expect("needle exists");
            line[..byte_idx].chars().count()
        };

        // JSON clusters exclude quotes, colons, commas, and braces
        term.select_word_at(TermPos {
            row: 0,
            col: col_of(json_line, "esp32-s3") + 3,
        });
        assert_eq!(term.selected_text().as_deref(), Some("esp32-s3"));

        // Clicking directly on '.' inside IPv4 selects the full IPv4 token
        term.select_word_at(TermPos {
            row: 0,
            col: col_of(json_line, "192.168.1.42") + 3,
        });
        assert_eq!(term.selected_text().as_deref(), Some("192.168.1.42"));

        // Negative float selects `-25.4` cleanly
        term.select_word_at(TermPos {
            row: 0,
            col: col_of(json_line, "-25.4"),
        });
        assert_eq!(term.selected_text().as_deref(), Some("-25.4"));

        // Bracketed tag, key=value, device path, and trailing period exclusion
        term.select_word_at(TermPos {
            row: 1,
            col: col_of(log_line, "INFO") + 1,
        });
        assert_eq!(term.selected_text().as_deref(), Some("INFO"));

        term.select_word_at(TermPos {
            row: 1,
            col: col_of(log_line, "sensor_temp") + 4,
        });
        assert_eq!(term.selected_text().as_deref(), Some("sensor_temp"));

        term.select_word_at(TermPos {
            row: 1,
            col: col_of(log_line, "25.4C") + 4,
        });
        assert_eq!(term.selected_text().as_deref(), Some("25.4C"));

        term.select_word_at(TermPos {
            row: 1,
            col: col_of(log_line, "/dev/ttyUSB0") + 5,
        });
        assert_eq!(term.selected_text().as_deref(), Some("/dev/ttyUSB0"));

        term.select_word_at(TermPos {
            row: 1,
            col: col_of(log_line, "0x1A2B") + 2,
        });
        assert_eq!(term.selected_text().as_deref(), Some("0x1A2B"));

        // Contiguous whitespace run and Vietnamese identifiers
        term.select_word_at(TermPos { row: 3, col: 6 });
        assert_eq!(term.selected_text().as_deref(), Some("   "));
        term.select_word_at(TermPos { row: 3, col: 10 });
        assert_eq!(term.selected_text().as_deref(), Some("Việt"));
        term.select_word_at(TermPos { row: 3, col: 16 });
        assert_eq!(term.selected_text().as_deref(), Some("dữ_liệu_01"));

        // Double-click & drag forward and backward always preserves anchor word
        let anchor_ip = TermPos {
            row: 0,
            col: col_of(json_line, "192.168.1.42") + 2,
        };
        let head_dev = TermPos {
            row: 0,
            col: col_of(json_line, "esp32-s3") + 1,
        };
        term.set_word_selection(anchor_ip, head_dev);
        assert_eq!(
            term.selected_text().as_deref(),
            Some(r#"esp32-s3","ip":"192.168.1.42"#)
        );

        // Triple-click on empty row 2 still marks line selection visually (`FullRow`)
        term.select_line(2);
        assert!(term.has_selection());
        let empty_slice = VisualRowSlice {
            logical_row: 2,
            col_start: 0,
            col_end: 0,
            is_continuation: false,
        };
        assert_eq!(
            term.slice_trailing_selection_fill(empty_slice, false),
            TrailingSelectionFill::FullRow
        );

        // Triple-click & drag reversed (`row 3` up to `row 1`) selects complete lines 1..=3
        term.set_line_selection(3, 1);
        assert_eq!(
            term.selected_text().as_deref(),
            Some(format!("{log_line}\n\n{vn_line}").as_str())
        );
    }
}
