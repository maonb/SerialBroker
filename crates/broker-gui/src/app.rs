//! Main application coordinator (`SerialBrokerApp`).

use crate::commands::GuiCommand;
use crate::config::{
    clamp_terminal_font_size, default_config_path, load_config, save_config_atomic, AppConfig,
    FramingChoice, LineEndingChoice, RailTab, SavedVirtualPort, SessionProfile,
    DEFAULT_TERMINAL_FONT_SIZE,
};
use crate::session::{
    format_payload_bounded, ConnectionSession, DisplayFormat, GuiLogEntry, VirtualPortRuntime,
    CLIENT_ID_GUI_SEND_BAR, CLIENT_ID_GUI_TERMINAL,
};
use crate::terminal::{split_paste_chunks, LineEnding, SearchMatch, SelectionGranularity, TermPos};
use crate::toast::ToastManager;
use crate::ui;
use broker_core::diagnostics::export_diagnostic_bundle;
use broker_core::platform::active_lock_holder_pid;
use broker_core::platform::privilege::{
    current_username, has_rw_access, run_privileged, Escalator, PrivilegeOutcome, PrivilegedAction,
    SecretPassword,
};
use broker_core::transport::scanner::{scan_os_ports, ScannedPort};
#[cfg(test)]
use broker_core::VirtualPortSpec;
use broker_core::{
    BrokerCommand, BrokerError, BrokerEvent, DataBits, FlowControl, Parity, PortConfig, StopBits,
    VirtualPortKind,
};
use eframe::egui;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Inter-line pacing delay when sending multi-line clipboard pastes over UART
/// so hardware RX FIFOs and target shells/bootloaders do not drop characters.
pub const PASTE_LINE_DELAY: Duration = Duration::from_millis(25);

/// Minimum frames per second for UI updates.
pub const MIN_FPS: u32 = 30;

/// Maximum frames per second for UI updates.
pub const MAX_FPS: u32 = 60;

/// Maximum events to process per frame to prevent UI stalls.
pub const MAX_EVENTS_PER_FRAME: usize = 256;

/// Maximum RX/TX payload bytes drained per UI frame (keeps high-speed bursts smooth at 60 FPS).
pub const MAX_BYTES_PER_FRAME: usize = 128 * 1024;

/// Maximum queued chunks in `paste_queue` (enforces bounded memory).
pub const MAX_PASTE_CHUNKS: usize = 4096;

/// Maximum bytes rendered per Packet Log row preview.
const MAX_PACKET_LOG_PREVIEW_BYTES: usize = 512;

/// Minimum interval between automatic live-stream search rescans (query edits remain instant).
const SEARCH_RESCAN_MIN_INTERVAL: Duration = Duration::from_millis(250);

/// Low-CPU repaint interval when disconnected and completely idle.
const IDLE_REPAINT_INTERVAL: Duration = Duration::from_millis(250);

/// Capacity of the bounded background-worker result channel.
const BG_RESULT_CHANNEL_CAPACITY: usize = 16;

/// Clamp FPS value to the valid range [MIN_FPS, MAX_FPS].
pub fn clamp_fps(fps: u32) -> u32 {
    fps.clamp(MIN_FPS, MAX_FPS)
}

/// Calculate frame interval duration for the given FPS.
pub fn frame_interval(fps: u32) -> Duration {
    Duration::from_secs_f64(1.0 / clamp_fps(fps) as f64)
}

impl From<LineEndingChoice> for LineEnding {
    fn from(c: LineEndingChoice) -> Self {
        match c {
            LineEndingChoice::Cr => LineEnding::Cr,
            LineEndingChoice::Lf => LineEnding::Lf,
            LineEndingChoice::CrLf => LineEnding::CrLf,
        }
    }
}

impl From<LineEnding> for LineEndingChoice {
    fn from(e: LineEnding) -> Self {
        match e {
            LineEnding::Cr => LineEndingChoice::Cr,
            LineEnding::Lf => LineEndingChoice::Lf,
            LineEnding::CrLf => LineEndingChoice::CrLf,
        }
    }
}

/// Input encoding mode for the bottom Send panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendMode {
    #[default]
    Text,
    Escaped,
    Hex,
}

/// Per-send line ending appended to the encoded payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SendLineEnding {
    None,
    Lf,
    Cr,
    #[default]
    CrLf,
}

impl SendLineEnding {
    pub fn bytes(self) -> &'static [u8] {
        match self {
            SendLineEnding::None => b"",
            SendLineEnding::Lf => b"\n",
            SendLineEnding::Cr => b"\r",
            SendLineEnding::CrLf => b"\r\n",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SendLineEnding::None => "None",
            SendLineEnding::Lf => "LF",
            SendLineEnding::Cr => "CR",
            SendLineEnding::CrLf => "CRLF",
        }
    }
}

/// Parse a flexible hex byte string (supports spaces, commas, colons, semicolons, hyphens, `0x` prefix).
pub fn parse_hex_bytes(input: &str) -> Result<Vec<u8>, String> {
    let mut digits = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() || matches!(ch, ',' | ':' | ';' | '-') {
            i += 1;
            continue;
        }
        if ch == '0' && i + 1 < chars.len() && matches!(chars[i + 1], 'x' | 'X') {
            i += 2;
            continue;
        }
        if ch.is_ascii_hexdigit() {
            digits.push(ch);
            i += 1;
        } else {
            return Err(format!("Invalid hex character '{ch}'"));
        }
    }
    if digits.len() % 2 != 0 {
        return Err("Odd number of hex digits (each byte needs 2 hex chars)".to_string());
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    let raw = digits.as_bytes();
    for pair in raw.chunks_exact(2) {
        let s = std::str::from_utf8(pair).map_err(|e| e.to_string())?;
        let byte = u8::from_str_radix(s, 16).map_err(|e| e.to_string())?;
        out.push(byte);
    }
    Ok(out)
}

/// Parse a UTF-8 string with C-style escapes (`\r`, `\n`, `\t`, `\0`, `\a`, `\b`, `\e`, `\\`, `\xHH`).
pub fn parse_escaped_string(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0x00),
            Some('a') => out.push(0x07),
            Some('b') => out.push(0x08),
            Some('e') => out.push(0x1B),
            Some('\\') => out.push(b'\\'),
            Some('x') | Some('X') => {
                let h1 = chars
                    .next()
                    .ok_or_else(|| "Incomplete \\xHH escape sequence".to_string())?;
                let h2 = chars
                    .next()
                    .ok_or_else(|| "Incomplete \\xHH escape sequence".to_string())?;
                if !h1.is_ascii_hexdigit() || !h2.is_ascii_hexdigit() {
                    return Err(format!("Invalid hex escape '\\x{h1}{h2}'"));
                }
                let s = format!("{h1}{h2}");
                let byte = u8::from_str_radix(&s, 16).map_err(|e| e.to_string())?;
                out.push(byte);
            }
            Some(other) => return Err(format!("Unsupported escape '\\{other}'")),
            None => return Err("Trailing backslash '\\' in escaped string".to_string()),
        }
    }
    Ok(out)
}

/// Encode send input according to `mode`, then append `ending`.
pub fn encode_send_payload(
    input: &str,
    mode: SendMode,
    ending: SendLineEnding,
) -> Result<Vec<u8>, String> {
    let mut bytes = match mode {
        SendMode::Text => input.as_bytes().to_vec(),
        SendMode::Escaped => parse_escaped_string(input)?,
        SendMode::Hex => parse_hex_bytes(input)?,
    };
    bytes.extend_from_slice(ending.bytes());
    Ok(bytes)
}

/// Format bytes as uppercase space-separated hex preview, truncated to `max_bytes`.
pub fn format_hex_preview(bytes: &[u8], max_bytes: usize) -> String {
    let shown = bytes.len().min(max_bytes);
    let mut out = String::with_capacity(shown * 3 + 16);
    for (i, &b) in bytes[..shown].iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&format!("{b:02X}"));
    }
    if bytes.len() > max_bytes {
        out.push_str(&format!(" ... (+{} more)", bytes.len() - max_bytes));
    }
    out
}

/// Transport kind selector inside the Virtual Port Editor dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VportTransportKind {
    Pty,
    Tcp,
    Rfc2217,
    UnixSocket,
}

/// Privilege escalation mode in the sudo dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeMode {
    TempAcl,
    PermanentDialout,
}

/// Snapshot produced asynchronously by the background OS port & lock scanner.
#[derive(Debug)]
pub struct PortScanSnapshot {
    pub ports: Result<Vec<ScannedPort>, String>,
    pub rw_access: HashMap<String, bool>,
    pub lock_pids: HashMap<String, Option<u32>>,
    pub notify_user: bool,
}

/// Async background worker results delivered non-blockingly to the UI thread.
#[derive(Debug)]
pub enum BackgroundResult {
    PortScan(PortScanSnapshot),
    ConfigSaveError(String),
    DiagnosticsExported(Result<PathBuf, String>),
    PrivilegeDone {
        device: String,
        outcome: Result<PrivilegeOutcome, String>,
    },
}

/// Cached filtered & formatted Packet Log entries to avoid per-frame O(N) formatting.
#[derive(Debug, Default)]
pub struct PacketLogCache {
    pub logs_revision: u64,
    pub filter_text: String,
    pub display_format: Option<DisplayFormat>,
    pub valid: bool,
    pub entries: Vec<String>,
}

/// Active modal dialog state.
#[derive(Debug, Clone)]
pub enum ActiveDialog {
    SessionEditor {
        draft: SessionProfile,
        is_new: bool,
    },
    VportEditor {
        draft: SavedVirtualPort,
        transport: VportTransportKind,
        pty_symlink: String,
        tcp_port: u16,
        unix_path: String,
        token_input: String,
        editing_index: Option<usize>,
        conflict_msg: Option<String>,
        last_conflict_key: Option<(VportTransportKind, String, u16)>,
        last_conflict_at: Instant,
    },
    PrivilegePrompt {
        device: String,
        mode: PrivilegeMode,
        password: String,
        use_pkexec: bool,
        in_progress: bool,
        error: Option<String>,
        attempts: u8,
    },
    Settings,
    CommandPalette {
        query: String,
    },
}

/// In-terminal search bar state (`Ctrl+F`).
#[derive(Debug, Clone)]
pub struct TerminalSearchState {
    pub open: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<SearchMatch>,
    pub current_match: Option<usize>,
    pub focus_input: bool,
    pub select_all_input: bool,
    pub scroll_to_active: bool,
    pub last_revision: u64,
    pub last_query: String,
    pub last_case_sensitive: bool,
    pub last_rescan_at: Instant,
}

impl Default for TerminalSearchState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            case_sensitive: false,
            matches: Vec::new(),
            current_match: None,
            focus_input: false,
            select_all_input: false,
            scroll_to_active: false,
            last_revision: u64::MAX,
            last_query: String::new(),
            last_case_sensitive: false,
            last_rescan_at: Instant::now() - SEARCH_RESCAN_MIN_INTERVAL,
        }
    }
}

impl TerminalSearchState {
    /// Return the currently focused `SearchMatch`, if any.
    pub fn active_match(&self) -> Option<SearchMatch> {
        let idx = self.current_match?;
        self.matches.get(idx).copied()
    }
}

/// Mouse pointer & multi-click selection state for the terminal viewport.
#[derive(Debug, Clone, Copy, Default)]
pub struct TerminalPointerState {
    /// True while the primary mouse button is held down from a press inside the terminal pane.
    pub active_drag: bool,
    /// Selection granularity for the current press/drag (`Char`, `Word`, or `Line`).
    pub granularity: SelectionGranularity,
    /// Selection anchor in logical terminal coordinates.
    pub anchor: Option<TermPos>,
    /// True when a double-click press landed on actual text (rather than blank margin).
    pub word_anchor_in_text: bool,
    /// Observed `TerminalBuffer::evicted_lines()` when `anchor` was recorded/synced.
    pub anchor_evicted_base: u64,
    /// `egui` timestamp (`InputState::time`, in seconds) of the previous primary press.
    pub last_press_time: Option<f64>,
    /// Screen position of the previous primary press.
    pub last_press_pos: Option<egui::Pos2>,
    /// Current multi-click streak (`1` = char, `2` = word/cluster, `3` = full line).
    pub click_streak: u8,
    /// Last measured outer `available_width` and resulting clickable `term_rect.width()`.
    pub last_layout_widths: Option<(f32, f32)>,
    /// Screen-space rectangle of the first rendered visual row (useful for layout diagnostics/tests).
    pub last_first_row_rect: Option<egui::Rect>,
}

impl TerminalPointerState {
    /// Keep `anchor` synchronized when the terminal scrollback ring buffer evicts oldest lines
    /// or when `TerminalBuffer::clear()` resets the buffer.
    pub fn sync_evictions(&mut self, current_evicted: u64) {
        if current_evicted < self.anchor_evicted_base {
            // Terminal buffer was cleared.
            self.anchor = None;
            self.active_drag = false;
            self.anchor_evicted_base = current_evicted;
        } else if current_evicted > self.anchor_evicted_base {
            let delta = (current_evicted - self.anchor_evicted_base) as usize;
            if let Some(ref mut anchor) = self.anchor {
                anchor.row = anchor.row.saturating_sub(delta);
            }
            self.anchor_evicted_base = current_evicted;
        }
    }
}

/// Main application state for SerialBroker GUI.
pub struct SerialBrokerApp {
    pub runtime: Option<tokio::runtime::Runtime>,
    pub config_path: Option<PathBuf>,
    pub config: AppConfig,
    pub config_dirty: bool,
    pub last_config_save: Instant,
    pub deleted_session_ids: Vec<String>,

    /// Index of the currently selected session in `config.sessions` (if any).
    pub active_session_idx: Option<usize>,
    /// Quick-connect / ad-hoc port settings when no saved session is active.
    pub adhoc_profile: SessionProfile,

    /// Live connection runtime state.
    pub session: ConnectionSession,

    /// Scanned OS serial ports & non-blocking status caches (populated off the UI thread).
    pub scanned_ports: Vec<ScannedPort>,
    pub port_rw_cache: HashMap<String, bool>,
    pub lock_pid_cache: HashMap<String, Option<u32>>,
    pub last_port_scan: Instant,
    pub port_scan_in_flight: bool,
    pub session_filter: String,

    /// Bounded background task result channel & serialized config-save mutex.
    bg_tx: mpsc::Sender<BackgroundResult>,
    bg_rx: mpsc::Receiver<BackgroundResult>,
    config_save_lock: Arc<tokio::sync::Mutex<()>>,
    pub last_window_title: String,

    /// Terminal UI interaction state.
    pub auto_scroll: bool,
    pub terminal_focused: bool,
    pub focus_terminal_next_frame: bool,
    pub pointer_state: TerminalPointerState,
    pub pending_paste: bool,
    pub focus_mode: bool,
    /// In-terminal search bar state (`Ctrl+F`).
    pub terminal_search: TerminalSearchState,
    /// Persistent OS clipboard handle (required on X11 to keep PRIMARY selection alive).
    pub clipboard: Option<arboard::Clipboard>,
    /// Queued line/chunk payloads for paced multi-line UART paste.
    pub paste_queue: VecDeque<Vec<u8>>,
    pub next_paste_at: Instant,

    /// Send bar input state.
    pub send_input: String,
    pub send_mode: SendMode,
    pub send_line_ending: SendLineEnding,
    pub last_text_line_ending: SendLineEnding,
    pub send_repeat_enabled: bool,
    pub send_repeat_ms: u64,
    pub next_repeat_at: Instant,
    control_request_counter: u64,

    /// Packet Log display state & cache.
    pub display_format: DisplayFormat,
    pub filter_text: String,
    pub packet_log_cache: PacketLogCache,

    /// Toasts and Event Log.
    pub toasts: ToastManager,

    /// Active modal dialog (if any).
    pub dialog: Option<ActiveDialog>,

    /// Pending command queued from menu/palette/shortcuts.
    pub pending_command: Option<GuiCommand>,
}

impl SerialBrokerApp {
    /// Create a new headless app instance for testing (does not touch disk config).
    pub fn new_headless(fps: u32) -> Self {
        let mut config = AppConfig::default();
        config.ui.target_fps = clamp_fps(fps);
        let (bg_tx, bg_rx) = mpsc::channel(BG_RESULT_CHANNEL_CAPACITY);
        Self {
            runtime: None,
            config_path: None,
            config,
            config_dirty: false,
            last_config_save: Instant::now(),
            deleted_session_ids: Vec::new(),
            active_session_idx: None,
            adhoc_profile: SessionProfile {
                name: "Quick Connect".to_string(),
                port_path: String::new(),
                ..SessionProfile::default()
            },
            session: ConnectionSession::new(),
            scanned_ports: Vec::new(),
            port_rw_cache: HashMap::new(),
            lock_pid_cache: HashMap::new(),
            last_port_scan: Instant::now(),
            port_scan_in_flight: false,
            session_filter: String::new(),
            bg_tx,
            bg_rx,
            config_save_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_window_title: String::new(),
            auto_scroll: true,
            terminal_focused: false,
            focus_terminal_next_frame: false,
            pointer_state: TerminalPointerState::default(),
            pending_paste: false,
            focus_mode: false,
            terminal_search: TerminalSearchState::default(),
            clipboard: None,
            paste_queue: VecDeque::new(),
            next_paste_at: Instant::now(),
            send_input: String::new(),
            send_mode: SendMode::Text,
            send_line_ending: SendLineEnding::CrLf,
            last_text_line_ending: SendLineEnding::CrLf,
            send_repeat_enabled: false,
            send_repeat_ms: 1000,
            next_repeat_at: Instant::now(),
            control_request_counter: 1,
            display_format: DisplayFormat::Raw,
            filter_text: String::new(),
            packet_log_cache: PacketLogCache::default(),
            toasts: ToastManager::new(),
            dialog: None,
            pending_command: None,
        }
    }

    /// Create a live GUI app instance backed by a multi-threaded Tokio runtime.
    pub fn new_live(
        fps: u32,
        mock_mode: bool,
        initial_session: Option<String>,
    ) -> Result<Self, BrokerError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(BrokerError::Io)?;

        let mut app = Self::new_headless(fps);
        app.runtime = Some(rt);
        app.clipboard = arboard::Clipboard::new().ok();

        let cfg_path = default_config_path();
        let (mut loaded_cfg, warn) = load_config(&cfg_path);
        // Mock mode is strictly per-run (CLI `--mock` only), never loaded from disk.
        loaded_cfg.ui.mock_mode = mock_mode;
        loaded_cfg.ui.target_fps = clamp_fps(loaded_cfg.ui.target_fps);
        loaded_cfg.ui.terminal_font_size =
            clamp_terminal_font_size(loaded_cfg.ui.terminal_font_size);
        app.config = loaded_cfg;
        app.config_path = Some(cfg_path);
        if let Some(msg) = warn {
            app.toasts.warn(msg);
        }

        if let Ok(ports) = scan_os_ports() {
            for p in &ports {
                app.port_rw_cache
                    .insert(p.port_name.clone(), has_rw_access(Path::new(&p.port_name)));
                app.lock_pid_cache
                    .insert(p.port_name.clone(), active_lock_holder_pid(&p.port_name));
            }
            app.scanned_ports = ports;
        }
        for s in &app.config.sessions {
            let eff = s.effective_port_path().to_string();
            if !eff.is_empty() && !app.lock_pid_cache.contains_key(&eff) {
                app.lock_pid_cache
                    .insert(eff.clone(), active_lock_holder_pid(&eff));
            }
        }

        // Restore last selected session if available
        if let Some(ref last_id) = app.config.last_session_id {
            if let Some(pos) = app.config.sessions.iter().position(|s| &s.id == last_id) {
                app.active_session_idx = Some(pos);
            }
        }

        if mock_mode {
            app.adhoc_profile.port_path = "mock0".to_string();
            app.toasts.info("Ready (Mock Mode)");
        } else if let Some(first) = app.scanned_ports.first() {
            app.adhoc_profile.port_path = first.port_name.clone();
            app.adhoc_profile.stable_id = first.stable_id.clone();
        }

        // Auto-connect if requested via CLI --session or profile.auto_connect
        if let Some(name) = initial_session {
            if let Some(pos) = app
                .config
                .sessions
                .iter()
                .position(|s| s.name.eq_ignore_ascii_case(&name))
            {
                app.select_session(pos);
                let _ = app.connect();
            } else {
                app.toasts.warn(format!("Session '{}' not found", name));
            }
        } else if let Some(pos) = app.config.sessions.iter().position(|s| s.auto_connect) {
            app.select_session(pos);
            let _ = app.connect();
        }

        Ok(app)
    }

    /// Access the currently active `SessionProfile` (either saved or ad-hoc).
    pub fn current_profile(&self) -> &SessionProfile {
        if let Some(idx) = self.active_session_idx {
            if let Some(s) = self.config.sessions.get(idx) {
                return s;
            }
        }
        &self.adhoc_profile
    }

    /// Mutably access the currently active `SessionProfile`.
    pub fn current_profile_mut(&mut self) -> &mut SessionProfile {
        if let Some(idx) = self.active_session_idx {
            if idx < self.config.sessions.len() {
                self.config_dirty = true;
                return &mut self.config.sessions[idx];
            }
        }
        &mut self.adhoc_profile
    }

    /// Delete a saved session by index, disconnecting if it was active.
    pub fn delete_session(&mut self, idx: usize) {
        if idx >= self.config.sessions.len() {
            return;
        }
        let removed_name = self.config.sessions[idx].name.clone();
        let was_active = self.active_session_idx == Some(idx);
        if was_active && self.session.is_connected() {
            self.disconnect();
        }
        let removed = self.config.sessions.remove(idx);
        self.deleted_session_ids.push(removed.id);
        match self.active_session_idx {
            Some(cur) if cur == idx => {
                self.active_session_idx = None;
                self.config.last_session_id = None;
            }
            Some(cur) if cur > idx => {
                self.active_session_idx = Some(cur - 1);
            }
            _ => {}
        }
        self.mark_config_dirty();
        self.toasts
            .info(format!("Deleted session '{removed_name}'"));
    }

    /// Select a saved session by index.
    pub fn select_session(&mut self, idx: usize) {
        if idx < self.config.sessions.len() {
            self.active_session_idx = Some(idx);
            self.config.last_session_id = Some(self.config.sessions[idx].id.clone());
            self.config_dirty = true;
        }
    }

    /// Mark config dirty so it will be saved atomically (debounced to 1s).
    pub fn mark_config_dirty(&mut self) {
        self.config_dirty = true;
    }

    /// Persist config if dirty and debounce window elapsed (or `force == true`).
    ///
    /// Runtime debounced saves execute asynchronously on the Tokio blocking pool so
    /// `fsync()` never stalls the 60 FPS UI thread; `force == true` (used in `Drop`)
    /// writes synchronously to guarantee durability on exit.
    pub fn maybe_save_config(&mut self, force: bool) {
        if !self.config_dirty {
            return;
        }
        if !force && self.last_config_save.elapsed() < Duration::from_secs(1) {
            return;
        }
        if let Some(ref path) = self.config_path {
            if !force {
                if let Some(ref rt) = self.runtime {
                    let path_owned = path.clone();
                    let cfg_snapshot = self.config.clone();
                    let deleted = std::mem::take(&mut self.deleted_session_ids);
                    let lock = Arc::clone(&self.config_save_lock);
                    let tx = self.bg_tx.clone();
                    rt.spawn(async move {
                        let _guard = lock.lock().await;
                        let res = tokio::task::spawn_blocking(move || {
                            save_config_atomic(&path_owned, &cfg_snapshot, &deleted)
                        })
                        .await;
                        if let Ok(Err(e)) = res {
                            let _ = tx.try_send(BackgroundResult::ConfigSaveError(e));
                        }
                    });
                    self.config_dirty = false;
                    self.last_config_save = Instant::now();
                    return;
                }
            }
            if let Err(e) = save_config_atomic(path, &self.config, &self.deleted_session_ids) {
                self.toasts.error(format!("Config save failed: {e}"));
            } else {
                self.deleted_session_ids.clear();
            }
        }
        self.config_dirty = false;
        self.last_config_save = Instant::now();
    }

    /// Cached non-blocking lookup of whether the current user has R/W access to `port_path`.
    pub fn cached_has_rw_access(&self, port_path: &str) -> bool {
        self.port_rw_cache.get(port_path).copied().unwrap_or(true)
    }

    /// Cached non-blocking lookup of the active SerialBroker lock-holder PID for `port_path`.
    pub fn cached_lock_holder_pid(&self, port_path: &str) -> Option<u32> {
        self.lock_pid_cache.get(port_path).copied().flatten()
    }

    /// Spawn an async background OS port, permission, and lockfile scan (zero UI stalls).
    pub fn trigger_port_scan(&mut self, notify_user: bool) {
        if self.port_scan_in_flight {
            return;
        }
        self.last_port_scan = Instant::now();
        let session_ports: Vec<String> = self
            .config
            .sessions
            .iter()
            .flat_map(|s| {
                let mut v = vec![s.port_path.clone()];
                if let Some(ref st) = s.stable_id {
                    if !st.trim().is_empty() {
                        v.push(st.clone());
                    }
                }
                v
            })
            .filter(|p| !p.trim().is_empty())
            .collect();

        if let Some(ref rt) = self.runtime {
            self.port_scan_in_flight = true;
            let tx = self.bg_tx.clone();
            rt.spawn_blocking(move || {
                let snapshot = run_port_scan_blocking(session_ports, notify_user);
                let _ = tx.try_send(BackgroundResult::PortScan(snapshot));
            });
        } else {
            // Headless unit test fallback
            let snapshot = run_port_scan_blocking(session_ports, notify_user);
            self.apply_port_scan_snapshot(snapshot);
        }
    }

    /// Refresh OS serial port list asynchronously.
    pub fn refresh_ports(&mut self) {
        self.trigger_port_scan(true);
    }

    /// Run an allowlisted privilege escalation (`sudo -S` or `pkexec`) off the UI thread.
    pub fn spawn_privilege_task(
        &mut self,
        device: String,
        mode: PrivilegeMode,
        password: Option<String>,
        use_pkexec: bool,
    ) {
        let tx = self.bg_tx.clone();
        let user = current_username();
        let dev_for_msg = device.clone();
        // Wrap password(s) in SecretPassword immediately so every buffer is volatile-zeroed on drop.
        let (secret_primary, secret_secondary) = match password {
            Some(pw) => {
                let sec2 = if matches!(mode, PrivilegeMode::PermanentDialout) {
                    Some(SecretPassword::new(pw.clone()))
                } else {
                    None
                };
                (Some(SecretPassword::new(pw)), sec2)
            }
            None => (None, None),
        };

        std::thread::spawn(move || {
            let primary_action = match mode {
                PrivilegeMode::TempAcl => PrivilegedAction::GrantTempAcl {
                    device: PathBuf::from(device.trim()),
                },
                PrivilegeMode::PermanentDialout => PrivilegedAction::AddUserToGroup {
                    group: "dialout".to_string(),
                },
            };
            let escalator = if use_pkexec {
                Escalator::Pkexec
            } else {
                Escalator::SudoStdin(
                    secret_primary.unwrap_or_else(|| SecretPassword::new(String::new())),
                )
            };
            let res = run_privileged(&primary_action, &user, escalator);
            let final_res = match res {
                Ok(PrivilegeOutcome::Success { stdout }) => {
                    if matches!(mode, PrivilegeMode::PermanentDialout) {
                        let acl = PrivilegedAction::GrantTempAcl {
                            device: PathBuf::from(device.trim()),
                        };
                        let esc2 = if use_pkexec {
                            Escalator::Pkexec
                        } else {
                            Escalator::SudoStdin(
                                secret_secondary
                                    .unwrap_or_else(|| SecretPassword::new(String::new())),
                            )
                        };
                        let _ = run_privileged(&acl, &user, esc2);
                    }
                    Ok(PrivilegeOutcome::Success { stdout })
                }
                Ok(other) => Ok(other),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.try_send(BackgroundResult::PrivilegeDone {
                device: dev_for_msg,
                outcome: final_res,
            });
        });
    }

    fn apply_port_scan_snapshot(&mut self, snapshot: PortScanSnapshot) {
        self.port_scan_in_flight = false;
        self.port_rw_cache = snapshot.rw_access;
        self.lock_pid_cache = snapshot.lock_pids;
        match snapshot.ports {
            Ok(new_ports) => {
                if snapshot.notify_user {
                    self.toasts
                        .info(format!("Found {} serial port(s)", new_ports.len()));
                } else {
                    for p in &new_ports {
                        let is_legacy = p.port_name.starts_with("/dev/ttyS")
                            && p.adapter_hint.is_none()
                            && p.stable_id.is_none();
                        if is_legacy {
                            continue;
                        }
                        let existed = self
                            .scanned_ports
                            .iter()
                            .any(|old| old.port_name == p.port_name);
                        if !existed {
                            let hint = p.adapter_hint.as_deref().unwrap_or("Serial");
                            self.toasts
                                .info(format!("Device plugged in: {} ({hint})", p.port_name));
                        }
                    }
                }
                self.scanned_ports = new_ports;
            }
            Err(e) => {
                if snapshot.notify_user {
                    self.toasts.error(format!("Port scan failed: {e}"));
                }
            }
        }
    }

    fn poll_background_results(&mut self) {
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BackgroundResult::PortScan(snapshot) => self.apply_port_scan_snapshot(snapshot),
                BackgroundResult::ConfigSaveError(err) => {
                    self.toasts.error(format!("Config save failed: {err}"));
                }
                BackgroundResult::DiagnosticsExported(Ok(path)) => {
                    self.toasts
                        .success(format!("Diagnostics exported to {}", path.display()));
                }
                BackgroundResult::DiagnosticsExported(Err(err)) => {
                    self.toasts.error(format!("Export failed: {err}"));
                }
                BackgroundResult::PrivilegeDone { device, outcome } => {
                    let mut should_reconnect = false;
                    let mut close_dialog = false;
                    if let Some(ActiveDialog::PrivilegePrompt {
                        ref mut in_progress,
                        ref mut error,
                        ref mut attempts,
                        ..
                    }) = self.dialog
                    {
                        *in_progress = false;
                        match outcome {
                            Ok(PrivilegeOutcome::Success { .. }) => {
                                self.toasts
                                    .success(format!("Permissions granted for {device}"));
                                close_dialog = true;
                                should_reconnect = true;
                            }
                            Ok(PrivilegeOutcome::WrongPassword) => {
                                *attempts = attempts.saturating_add(1);
                                *error = Some(format!(
                                    "Incorrect sudo password (attempt {}/3).",
                                    *attempts
                                ));
                            }
                            Ok(PrivilegeOutcome::NotInSudoers) => {
                                *error = Some(
                                    "User is not in sudoers. Use 'Copy Command' as root."
                                        .to_string(),
                                );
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
                    } else if matches!(outcome, Ok(PrivilegeOutcome::Success { .. })) {
                        self.toasts
                            .success(format!("Permissions granted for {device}"));
                        should_reconnect = true;
                    }
                    if close_dialog {
                        self.dialog = None;
                    }
                    if should_reconnect {
                        self.port_rw_cache.insert(device, true);
                        if let Err(e) = self.connect() {
                            self.toasts.error(format!("Reconnect failed: {e}"));
                        }
                    }
                }
            }
        }
    }

    /// Connect using the current profile and auto-activate saved virtual ports.
    pub fn connect(&mut self) -> Result<(), BrokerError> {
        let rt = self
            .runtime
            .as_ref()
            .ok_or_else(|| BrokerError::Transport("Tokio runtime not initialized".to_string()))?;

        let mock_mode = self.config.ui.mock_mode;
        let profile = self.current_profile().clone();
        let override_port = if mock_mode && profile.effective_port_path().trim().is_empty() {
            Some("mock0")
        } else {
            None
        };
        let cfg: PortConfig = profile.to_port_config(override_port);
        let port_label = cfg.port_name.clone();
        let baud = cfg.baud_rate;

        if let Err(err) = self.session.connect(rt, cfg, mock_mode) {
            if matches!(err, BrokerError::PermissionDenied(_)) {
                self.open_privilege_prompt(port_label);
            }
            return Err(err);
        }
        self.focus_terminal_next_frame = true;
        self.lock_pid_cache
            .insert(port_label.clone(), Some(std::process::id()));
        self.trigger_port_scan(false);

        let msg = if mock_mode {
            format!("Connected (Mock): {port_label} @ {baud}")
        } else {
            format!("Connected: {port_label} @ {baud}")
        };
        self.toasts.success(msg.clone());
        self.session.push_log(GuiLogEntry {
            seq: 0,
            text: msg,
            payload: None,
        });

        // Auto-activate saved virtual ports marked auto_activate or was_active
        let saved_vports = self.current_profile().virtual_ports.clone();
        if !saved_vports.is_empty() {
            if let Some(ref rt) = self.runtime {
                let results = self.session.activate_saved_vports(rt, &saved_vports);
                for (id, res) in results {
                    match res {
                        Ok(ep) => self
                            .toasts
                            .info(format!("Virtual port '{id}' active at {ep}")),
                        Err(e) => self.toasts.warn(format!("Virtual port '{id}' failed: {e}")),
                    }
                }
            }
        }

        Ok(())
    }

    /// Gracefully disconnect while preserving all saved virtual port definitions.
    pub fn disconnect(&mut self) {
        self.paste_queue.clear();
        let prev_port = self.current_profile().effective_port_path().to_string();
        self.session.disconnect(self.runtime.as_ref());
        if !prev_port.is_empty() {
            self.lock_pid_cache.insert(prev_port, None);
        }
        self.trigger_port_scan(false);
        self.toasts.info("Disconnected");
    }

    /// Toggle a saved virtual port by ID (auto-connects if disconnected).
    pub fn toggle_saved_virtual_port(&mut self, id: &str) {
        let is_active = self.session.is_vport_active(id);

        if is_active {
            self.session
                .deactivate_virtual_port(self.runtime.as_ref(), id);
            if let Some(vp) = self
                .current_profile_mut()
                .virtual_ports
                .iter_mut()
                .find(|v| v.id == id)
            {
                vp.was_active = false;
            }
            self.toasts.info(format!("Deactivated virtual port '{id}'"));
        } else {
            if !self.session.is_connected() {
                if let Err(e) = self.connect() {
                    self.toasts
                        .error(format!("Connect failed before activating '{id}': {e}"));
                    return;
                }
                // `connect()` may have already auto-activated this virtual port.
                if self.session.is_vport_active(id) {
                    return;
                }
            }
            let vp_opt = self
                .current_profile()
                .virtual_ports
                .iter()
                .find(|v| v.id == id)
                .cloned();
            if let Some(vp) = vp_opt {
                if let Some(ref rt) = self.runtime {
                    match self
                        .session
                        .activate_virtual_port(rt, vp.to_spec(), vp.token.clone())
                    {
                        Ok(ep) => {
                            if let Some(v) = self
                                .current_profile_mut()
                                .virtual_ports
                                .iter_mut()
                                .find(|v| v.id == id)
                            {
                                v.was_active = true;
                            }
                            self.toasts
                                .success(format!("Virtual port '{id}' active at {ep}"));
                        }
                        Err(e) => {
                            self.toasts.error(format!("Activate '{id}' failed: {e}"));
                        }
                    }
                }
            }
        }
    }

    /// Activate all saved virtual ports for the current session.
    pub fn activate_all_vports(&mut self) {
        let ids: Vec<String> = self
            .current_profile()
            .virtual_ports
            .iter()
            .map(|v| v.id.clone())
            .collect();
        for id in ids {
            if !matches!(
                self.session.vport_state(&id),
                VirtualPortRuntime::Active { .. }
            ) {
                self.toggle_saved_virtual_port(&id);
            }
        }
    }

    /// Deactivate all active virtual ports for the current session.
    pub fn deactivate_all_vports(&mut self) {
        let ids: Vec<String> = self
            .current_profile()
            .virtual_ports
            .iter()
            .map(|v| v.id.clone())
            .collect();
        for id in ids {
            if matches!(
                self.session.vport_state(&id),
                VirtualPortRuntime::Active { .. }
            ) {
                self.toggle_saved_virtual_port(&id);
            }
        }
    }

    /// Add or update a saved virtual port definition on the current profile.
    pub fn upsert_saved_vport(
        &mut self,
        vp: SavedVirtualPort,
        editing_index: Option<usize>,
    ) -> Result<(), BrokerError> {
        if vp.id.trim().is_empty() {
            return Err(BrokerError::InvalidConfig(
                "Virtual port ID cannot be empty".to_string(),
            ));
        }
        let dup = self
            .current_profile()
            .virtual_ports
            .iter()
            .enumerate()
            .any(|(i, existing)| existing.id == vp.id && Some(i) != editing_index);
        if dup {
            return Err(BrokerError::InvalidConfig(format!(
                "Virtual port ID '{}' already exists",
                vp.id
            )));
        }

        let profile = self.current_profile_mut();
        if let Some(idx) = editing_index {
            if idx < profile.virtual_ports.len() {
                profile.virtual_ports[idx] = vp;
            }
        } else {
            profile.virtual_ports.push(vp);
        }
        self.mark_config_dirty();
        Ok(())
    }

    /// Remove a saved virtual port definition (and deactivate it if running).
    pub fn delete_saved_vport(&mut self, id: &str) -> bool {
        self.session
            .deactivate_virtual_port(self.runtime.as_ref(), id);
        let profile = self.current_profile_mut();
        let before = profile.virtual_ports.len();
        profile.virtual_ports.retain(|v| v.id != id);
        let removed = profile.virtual_ports.len() < before;
        if removed {
            self.mark_config_dirty();
        }
        removed
    }

    /// Suggest the next truly free TCP port on `127.0.0.1` starting at 2999
    /// (safe across multiple concurrent SerialBroker instances).
    pub fn suggest_free_tcp_port(&self) -> u16 {
        let used: Vec<u16> = self
            .current_profile()
            .virtual_ports
            .iter()
            .filter_map(|v| match v.kind {
                VirtualPortKind::TcpLoopback { port } | VirtualPortKind::Rfc2217 { port } => {
                    Some(port)
                }
                _ => None,
            })
            .collect();
        for port in 2999..=65535 {
            if !used.contains(&port) && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                return port;
            }
        }
        8080
    }

    /// Send raw bytes through the active connection (interactive terminal).
    pub fn send_raw_bytes(&mut self, bytes: &[u8]) -> Result<usize, BrokerError> {
        let local_echo = self.current_profile().local_echo;
        self.session.send_raw_bytes(bytes, local_echo)
    }

    /// Encode and send `self.send_input` using the active `send_mode` and `send_line_ending`.
    pub fn send_current_input(&mut self, clear_after: bool) {
        if self.send_input.is_empty() {
            return;
        }
        let raw_input = self.send_input.clone();
        match encode_send_payload(&raw_input, self.send_mode, self.send_line_ending) {
            Ok(bytes) => {
                if bytes.is_empty() {
                    return;
                }
                let local_echo =
                    self.current_profile().local_echo && self.send_mode != SendMode::Hex;
                match self
                    .session
                    .send_raw_bytes_as(CLIENT_ID_GUI_SEND_BAR, &bytes, local_echo)
                {
                    Ok(_) => {
                        self.config.push_send_history(raw_input);
                        self.mark_config_dirty();
                        if clear_after {
                            self.send_input.clear();
                        }
                    }
                    Err(e) => {
                        self.toasts.warn(format!("Send failed: {e}"));
                    }
                }
            }
            Err(err) => {
                self.toasts.warn(format!("Invalid send payload: {err}"));
            }
        }
    }

    /// Pump periodic auto-repeat send timer when enabled.
    fn pump_repeat_send(&mut self) {
        if !self.send_repeat_enabled {
            return;
        }
        if !self.session.is_connected() {
            self.send_repeat_enabled = false;
            self.toasts.info("Auto Repeat stopped (disconnected)");
            return;
        }
        let now = Instant::now();
        if now < self.next_repeat_at {
            return;
        }
        if self.send_input.is_empty() {
            self.send_repeat_enabled = false;
            self.toasts.warn("Auto Repeat stopped (empty payload)");
            return;
        }
        match encode_send_payload(&self.send_input, self.send_mode, self.send_line_ending) {
            Ok(bytes) if !bytes.is_empty() => {
                let local_echo =
                    self.current_profile().local_echo && self.send_mode != SendMode::Hex;
                if let Err(e) =
                    self.session
                        .send_raw_bytes_as(CLIENT_ID_GUI_SEND_BAR, &bytes, local_echo)
                {
                    self.send_repeat_enabled = false;
                    self.toasts.warn(format!("Auto Repeat stopped: {e}"));
                    return;
                }
            }
            Ok(_) => {
                self.send_repeat_enabled = false;
                return;
            }
            Err(err) => {
                self.send_repeat_enabled = false;
                self.toasts.warn(format!("Auto Repeat stopped: {err}"));
                return;
            }
        }
        let interval = Duration::from_millis(self.send_repeat_ms.max(10));
        self.next_repeat_at = now + interval;
    }

    /// Update baud rate on the active profile and apply live to the engine if connected.
    pub fn apply_baud_rate(&mut self, baud_rate: u32) {
        let clamped = baud_rate.max(1);
        self.current_profile_mut().baud_rate = clamped;
        self.mark_config_dirty();
        if let Some(ref handle) = self.session.handle {
            let req_id = self.control_request_counter;
            self.control_request_counter = self.control_request_counter.wrapping_add(1);
            if let Err(e) = handle.try_send_command(BrokerCommand::SetBaudRate {
                client_id: CLIENT_ID_GUI_TERMINAL,
                request_id: req_id,
                baud_rate: clamped,
            }) {
                self.toasts.error(format!("Set baud rate failed: {e}"));
            }
        }
    }

    /// Update hardware DTR/RTS control lines live on the active connection.
    pub fn apply_control_lines(&mut self, dtr: Option<bool>, rts: Option<bool>) {
        if let Some(ref handle) = self.session.handle {
            let req_id = self.control_request_counter;
            self.control_request_counter = self.control_request_counter.wrapping_add(1);
            if let Err(e) = handle.try_send_command(BrokerCommand::SetControlLines {
                client_id: CLIENT_ID_GUI_TERMINAL,
                request_id: req_id,
                dtr,
                rts,
            }) {
                self.toasts.error(format!("Set DTR/RTS failed: {e}"));
            }
        } else {
            self.toasts.warn("Connect to a serial port first");
        }
    }

    /// Purge hardware RX and/or TX serial buffers live on the active connection.
    pub fn purge_serial_buffers(&mut self, rx: bool, tx: bool) {
        if let Some(ref handle) = self.session.handle {
            let req_id = self.control_request_counter;
            self.control_request_counter = self.control_request_counter.wrapping_add(1);
            if let Err(e) = handle.try_send_command(BrokerCommand::Purge {
                client_id: CLIENT_ID_GUI_TERMINAL,
                request_id: req_id,
                rx,
                tx,
            }) {
                self.toasts.error(format!("Purge failed: {e}"));
            } else {
                self.toasts.info("Purged serial hardware buffers");
            }
        } else {
            self.toasts.warn("Connect to a serial port first");
        }
    }

    /// Update framing mode live on the active engine if connected.
    pub fn apply_framing(&mut self, framing: FramingChoice) {
        self.current_profile_mut().framing = framing;
        if let Some(ref handle) = self.session.handle {
            if let Err(e) =
                handle.try_send_command(BrokerCommand::SetFraming(framing.into_framing_mode()))
            {
                self.toasts.error(format!("Set framing failed: {e}"));
            }
        }
    }

    /// Filtered and formatted packet log entries (bounded payload preview per row).
    pub fn filtered_logs(&self) -> Vec<String> {
        let filter_lower = self.filter_text.to_lowercase();
        self.session
            .logs
            .iter()
            .filter(|entry| {
                if filter_lower.is_empty() {
                    return true;
                }
                entry.text.to_lowercase().contains(&filter_lower)
            })
            .map(|entry| {
                if let Some(ref payload) = entry.payload {
                    format!(
                        "{}: {}",
                        entry.text,
                        format_payload_bounded(
                            payload,
                            self.display_format,
                            MAX_PACKET_LOG_PREVIEW_BYTES
                        )
                    )
                } else {
                    entry.text.clone()
                }
            })
            .collect()
    }

    /// Cached filtered and formatted packet log entries (O(1) when logs, filter, and format are unchanged).
    pub fn filtered_logs_cached(&mut self) -> &[String] {
        let rev = self.session.logs_revision;
        let unchanged = self.packet_log_cache.valid
            && self.packet_log_cache.logs_revision == rev
            && self.packet_log_cache.display_format == Some(self.display_format)
            && self.packet_log_cache.filter_text == self.filter_text;
        if !unchanged {
            let entries = self.filtered_logs();
            self.packet_log_cache = PacketLogCache {
                logs_revision: rev,
                filter_text: self.filter_text.clone(),
                display_format: Some(self.display_format),
                valid: true,
                entries,
            };
        }
        &self.packet_log_cache.entries
    }

    /// Open the in-app sudo privilege escalation dialog for `device`.
    pub fn open_privilege_prompt(&mut self, device: String) {
        self.dialog = Some(ActiveDialog::PrivilegePrompt {
            device,
            mode: PrivilegeMode::TempAcl,
            password: String::new(),
            use_pkexec: false,
            in_progress: false,
            error: None,
            attempts: 0,
        });
    }

    /// Background 2-second port auto-refresh (non-blocking, runs on Tokio blocking pool).
    fn poll_hotplug_ports(&mut self) {
        if self.runtime.is_none() || self.last_port_scan.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.trigger_port_scan(false);
    }

    /// Execute a registered `GuiCommand`.
    pub fn execute_command(&mut self, cmd: GuiCommand) {
        match cmd {
            GuiCommand::ToggleConnect => {
                if self.session.is_connected() {
                    self.disconnect();
                } else if let Err(e) = self.connect() {
                    self.toasts.error(format!("Connect failed: {e}"));
                }
            }
            GuiCommand::NewSession => {
                let mut draft = SessionProfile::default();
                if let Some(first) = self.scanned_ports.first() {
                    draft.port_path = first.port_name.clone();
                    draft.stable_id = first.stable_id.clone();
                }
                self.dialog = Some(ActiveDialog::SessionEditor {
                    draft,
                    is_new: true,
                });
            }
            GuiCommand::EditCurrentSession => {
                let is_new = self.active_session_idx.is_none();
                let draft = self.current_profile().clone();
                self.dialog = Some(ActiveDialog::SessionEditor { draft, is_new });
            }
            GuiCommand::RefreshPorts => self.refresh_ports(),
            GuiCommand::ToggleSidebar => {
                self.config.ui.sidebar_open = !self.config.ui.sidebar_open;
                self.mark_config_dirty();
            }
            GuiCommand::ToggleDock => {
                self.config.ui.dock_open = !self.config.ui.dock_open;
                self.mark_config_dirty();
            }
            GuiCommand::ToggleFocusMode => {
                self.focus_mode = !self.focus_mode;
            }
            GuiCommand::OpenVirtualPorts => {
                self.config.ui.active_rail = RailTab::VirtualPorts;
                self.config.ui.sidebar_open = true;
                self.mark_config_dirty();
            }
            GuiCommand::ActivateAllVports => self.activate_all_vports(),
            GuiCommand::DeactivateAllVports => self.deactivate_all_vports(),
            GuiCommand::FindInTerminal => self.open_terminal_search(),
            GuiCommand::ClearTerminal => {
                self.session.terminal.clear();
            }
            GuiCommand::ToggleLineWrap => {
                self.config.ui.terminal_wrap = !self.config.ui.terminal_wrap;
                self.mark_config_dirty();
                let state = if self.config.ui.terminal_wrap {
                    "ON (soft wrap)"
                } else {
                    "OFF (horizontal scroll)"
                };
                self.toasts.info(format!("Terminal Line Wrap: {state}"));
            }
            GuiCommand::ZoomIn => {
                self.config.ui.terminal_font_size =
                    clamp_terminal_font_size(self.config.ui.terminal_font_size + 1.0);
                self.mark_config_dirty();
            }
            GuiCommand::ZoomOut => {
                self.config.ui.terminal_font_size =
                    clamp_terminal_font_size(self.config.ui.terminal_font_size - 1.0);
                self.mark_config_dirty();
            }
            GuiCommand::ResetZoom => {
                self.config.ui.terminal_font_size = DEFAULT_TERMINAL_FONT_SIZE;
                self.mark_config_dirty();
            }
            GuiCommand::FixPermissions => {
                let dev = self.current_profile().effective_port_path().to_string();
                let target = if dev.is_empty() {
                    "/dev/ttyUSB0".to_string()
                } else {
                    dev
                };
                self.open_privilege_prompt(target);
            }
            GuiCommand::OpenSettings => {
                self.dialog = Some(ActiveDialog::Settings);
            }
            GuiCommand::ExportDiagnostics => {
                let logs = self.filtered_logs();
                let output_path = std::env::temp_dir().join("serialbroker_diagnostics.txt");
                if let Some(ref rt) = self.runtime {
                    let tx = self.bg_tx.clone();
                    self.toasts.info("Exporting diagnostics bundle...");
                    rt.spawn_blocking(move || {
                        let res = export_diagnostic_bundle(&output_path, &logs)
                            .map_err(|e| e.to_string());
                        let _ = tx.try_send(BackgroundResult::DiagnosticsExported(res));
                    });
                } else {
                    match export_diagnostic_bundle(&output_path, &logs) {
                        Ok(path) => {
                            self.toasts
                                .success(format!("Diagnostics exported to {}", path.display()));
                        }
                        Err(e) => {
                            self.toasts.error(format!("Export failed: {e}"));
                        }
                    }
                }
            }
            GuiCommand::OpenCommandPalette => {
                self.dialog = Some(ActiveDialog::CommandPalette {
                    query: String::new(),
                });
            }
        }
    }

    /// Sync selected terminal text to the Linux X11/Wayland PRIMARY selection
    /// so middle-click paste works across SerialBroker and other apps.
    pub fn sync_primary_selection(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            use arboard::{LinuxClipboardKind, SetExtLinux};
            if self.clipboard.is_none() {
                self.clipboard = arboard::Clipboard::new().ok();
            }
            if let Some(ref mut cb) = self.clipboard {
                let _ = cb
                    .set()
                    .clipboard(LinuxClipboardKind::Primary)
                    .text(text.to_owned());
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = text;
        }
    }

    /// Read text for a middle-click paste: prefers Linux PRIMARY selection,
    /// falling back to the standard OS clipboard.
    pub fn read_middle_click_paste(&mut self) -> Option<String> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let cb = self.clipboard.as_mut()?;

        #[cfg(target_os = "linux")]
        {
            use arboard::{GetExtLinux, LinuxClipboardKind};
            if let Ok(primary) = cb.get().clipboard(LinuxClipboardKind::Primary).text() {
                if !primary.is_empty() {
                    return Some(primary);
                }
            }
        }

        cb.get_text().ok().filter(|s| !s.is_empty())
    }

    /// Read text directly from the standard OS clipboard (`Ctrl+C`).
    pub fn read_clipboard_paste(&mut self) -> Option<String> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let cb = self.clipboard.as_mut()?;
        cb.get_text().ok().filter(|s| !s.is_empty())
    }

    /// Enqueue single-line or multi-line paste text for paced UART transmission.
    pub fn enqueue_paste(&mut self, text: &str, line_ending: LineEnding) {
        let mut chunks = split_paste_chunks(text, line_ending).into_iter();
        let Some(first) = chunks.next() else {
            return;
        };
        if let Err(e) = self.send_raw_bytes(&first) {
            self.toasts.warn(format!("Not connected: {e}"));
            return;
        }
        let remaining: Vec<Vec<u8>> = chunks.collect();
        if !remaining.is_empty() {
            let room = MAX_PASTE_CHUNKS.saturating_sub(self.paste_queue.len());
            let total_chunks = remaining.len() + 1;
            let truncated = remaining.len().saturating_sub(room);
            self.paste_queue.extend(remaining.into_iter().take(room));
            self.next_paste_at = Instant::now() + PASTE_LINE_DELAY;
            if truncated > 0 {
                self.toasts.warn(format!(
                    "Paste exceeded {MAX_PASTE_CHUNKS}-chunk limit; truncated {truncated} chunk(s)"
                ));
            } else {
                self.toasts
                    .info(format!("Pasting {total_chunks} lines/chunks..."));
            }
        }
    }

    /// Pump one paced multi-line paste chunk when its inter-line delay has elapsed.
    pub fn pump_paste_queue(&mut self) {
        if self.paste_queue.is_empty() || Instant::now() < self.next_paste_at {
            return;
        }
        if let Some(chunk) = self.paste_queue.pop_front() {
            if let Err(e) = self.send_raw_bytes(&chunk) {
                self.paste_queue.clear();
                self.toasts.warn(format!("Paste aborted: {e}"));
                return;
            }
            if !self.paste_queue.is_empty() {
                self.next_paste_at = Instant::now() + PASTE_LINE_DELAY;
            }
        }
    }

    /// Cancel any in-flight multi-line paste.
    pub fn cancel_paste(&mut self) {
        if !self.paste_queue.is_empty() {
            let dropped = self.paste_queue.len();
            self.paste_queue.clear();
            self.toasts
                .info(format!("Cancelled paste ({dropped} chunks remaining)"));
        }
    }

    /// Returns true when the terminal pane (rather than the Welcome view) is visible.
    pub fn is_terminal_visible(&self) -> bool {
        self.session.is_connected() || self.session.terminal.has_non_empty_content()
    }

    /// Open (or re-focus) the in-terminal search bar (`Ctrl+F`).
    pub fn open_terminal_search(&mut self) {
        if !self.is_terminal_visible() {
            self.toasts.info("No terminal output to search");
            return;
        }
        if let Some(selected) = self
            .session
            .terminal
            .selected_text()
            .filter(|s| !s.is_empty() && !s.contains('\n'))
        {
            self.terminal_search.query = selected;
        }
        self.terminal_search.open = true;
        self.terminal_search.focus_input = true;
        self.terminal_search.select_all_input = true;
        self.focus_terminal_next_frame = false;
        self.terminal_focused = false;
        self.sync_terminal_search(true);
    }

    /// Close the in-terminal search bar and restore focus to the terminal pane.
    pub fn close_terminal_search(&mut self) {
        self.terminal_search.open = false;
        self.terminal_search.focus_input = false;
        self.terminal_search.select_all_input = false;
        self.terminal_search.scroll_to_active = false;
        self.focus_terminal_next_frame = true;
    }

    /// Recompute terminal search matches when the query, case sensitivity, or terminal buffer changed.
    pub fn sync_terminal_search(&mut self, scroll_if_changed: bool) {
        if !self.terminal_search.open {
            return;
        }
        let rev = self.session.terminal.revision();
        let query_changed = self.terminal_search.query != self.terminal_search.last_query
            || self.terminal_search.case_sensitive != self.terminal_search.last_case_sensitive;
        if !query_changed && rev == self.terminal_search.last_revision {
            return;
        }
        // Throttle automatic live-stream re-indexing to 4 Hz while keeping user query edits instant.
        if !query_changed
            && self.terminal_search.last_rescan_at.elapsed() < SEARCH_RESCAN_MIN_INTERVAL
        {
            return;
        }

        self.terminal_search.matches = self.session.terminal.find_matches(
            &self.terminal_search.query,
            self.terminal_search.case_sensitive,
        );
        self.terminal_search.last_revision = rev;
        self.terminal_search.last_query = self.terminal_search.query.clone();
        self.terminal_search.last_case_sensitive = self.terminal_search.case_sensitive;
        self.terminal_search.last_rescan_at = Instant::now();

        if self.terminal_search.matches.is_empty() {
            self.terminal_search.current_match = None;
        } else if query_changed || self.terminal_search.current_match.is_none() {
            self.terminal_search.current_match = Some(0);
            if scroll_if_changed {
                self.terminal_search.scroll_to_active = true;
                self.auto_scroll = false;
            }
        } else if let Some(idx) = self.terminal_search.current_match {
            self.terminal_search.current_match =
                Some(idx.min(self.terminal_search.matches.len() - 1));
        }
    }

    /// Advance to the next terminal search match (wrapping around).
    pub fn terminal_search_next(&mut self) {
        self.sync_terminal_search(false);
        let len = self.terminal_search.matches.len();
        if len == 0 {
            return;
        }
        let next = match self.terminal_search.current_match {
            Some(idx) => (idx + 1) % len,
            None => 0,
        };
        self.terminal_search.current_match = Some(next);
        self.terminal_search.scroll_to_active = true;
        self.auto_scroll = false;
    }

    /// Move to the previous terminal search match (wrapping around).
    pub fn terminal_search_prev(&mut self) {
        self.sync_terminal_search(false);
        let len = self.terminal_search.matches.len();
        if len == 0 {
            return;
        }
        let prev = match self.terminal_search.current_match {
            Some(0) | None => len - 1,
            Some(idx) => idx - 1,
        };
        self.terminal_search.current_match = Some(prev);
        self.terminal_search.scroll_to_active = true;
        self.auto_scroll = false;
    }

    /// Handle global keyboard shortcuts (`Ctrl+Shift+*`, `Ctrl+F`, `Ctrl+B`, `Ctrl+J`, `F11`).
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let mut triggered = None;
        let mut search_nav: i8 = 0;
        ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            let shift = i.modifiers.shift;
            if ctrl && shift && i.key_pressed(egui::Key::P) {
                triggered = Some(GuiCommand::OpenCommandPalette);
            } else if ctrl && shift && i.key_pressed(egui::Key::O) {
                triggered = Some(GuiCommand::ToggleConnect);
            } else if ctrl && shift && i.key_pressed(egui::Key::N) {
                triggered = Some(GuiCommand::NewSession);
            } else if ctrl && shift && i.key_pressed(egui::Key::E) {
                triggered = Some(GuiCommand::EditCurrentSession);
            } else if ctrl && shift && i.key_pressed(egui::Key::K) {
                triggered = Some(GuiCommand::ClearTerminal);
            } else if ctrl
                && !i.modifiers.alt
                && i.key_pressed(egui::Key::F)
                && self.dialog.is_none()
            {
                triggered = Some(GuiCommand::FindInTerminal);
            } else if self.terminal_search.open
                && self.dialog.is_none()
                && !self.terminal_focused
                && !ctrl
                && !i.modifiers.alt
                && i.key_pressed(egui::Key::F3)
            {
                search_nav = if shift { -1 } else { 1 };
            } else if ctrl && !shift && i.key_pressed(egui::Key::B) && !self.terminal_focused {
                triggered = Some(GuiCommand::ToggleSidebar);
            } else if ctrl && !shift && i.key_pressed(egui::Key::J) && !self.terminal_focused {
                triggered = Some(GuiCommand::ToggleDock);
            } else if ctrl && !shift && i.key_pressed(egui::Key::Comma) {
                triggered = Some(GuiCommand::OpenSettings);
            } else if ctrl && (i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals)) {
                triggered = Some(GuiCommand::ZoomIn);
            } else if ctrl && !shift && i.key_pressed(egui::Key::Minus) {
                triggered = Some(GuiCommand::ZoomOut);
            } else if ctrl && !shift && i.key_pressed(egui::Key::Num0) {
                triggered = Some(GuiCommand::ResetZoom);
            } else if i.modifiers.alt && !ctrl && !shift && i.key_pressed(egui::Key::Z) {
                triggered = Some(GuiCommand::ToggleLineWrap);
            } else if i.key_pressed(egui::Key::F11) {
                triggered = Some(GuiCommand::ToggleFocusMode);
            }
        });
        if let Some(cmd) = triggered {
            self.execute_command(cmd);
        } else if search_nav > 0 {
            self.terminal_search_next();
        } else if search_nav < 0 {
            self.terminal_search_prev();
        }
    }

    /// Render the full GUI shell.
    pub fn render_ui(&mut self, ctx: &egui::Context) {
        self.toasts.prune_expired();
        self.handle_shortcuts(ctx);

        // Responsive auto-collapse when window is narrow
        let screen_w = ctx.screen_rect().width();
        if screen_w > 0.0 && screen_w < 1100.0 && self.config.ui.sidebar_open {
            // Keep rail visible; user can still toggle sidebar explicitly
        }

        // Dynamic window title (only emit OS viewport command when changed)
        let title = if self.session.is_connected() {
            let p = self.current_profile();
            format!(
                "SerialBroker — {} — {} @{}",
                p.name,
                p.effective_port_path(),
                p.baud_rate
            )
        } else {
            "SerialBroker".to_string()
        };
        if title != self.last_window_title {
            self.last_window_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        if !self.focus_mode {
            ui::render_menu_and_tab_bar(ctx, self);
            ui::render_sidebar_and_rail(ctx, self);
        }

        ui::render_status_bar(ctx, self);

        if !self.focus_mode {
            ui::render_bottom_dock(ctx, self);
        }

        ui::render_central_workspace(ctx, self);
        ui::render_toasts(ctx, self);
        ui::render_dialogs(ctx, self);

        if let Some(cmd) = self.pending_command.take() {
            self.execute_command(cmd);
        }
    }

    // -----------------------------------------------------------------------
    // Compatibility helpers for existing tests
    // -----------------------------------------------------------------------

    #[cfg(test)]
    pub fn add_live_virtual_port(
        &mut self,
        spec: VirtualPortSpec,
        token: Option<String>,
    ) -> Result<String, BrokerError> {
        let rt = self
            .runtime
            .as_ref()
            .ok_or_else(|| BrokerError::Transport("Tokio runtime not initialized".to_string()))?;
        let ep = self
            .session
            .activate_virtual_port(rt, spec.clone(), token.clone())?;
        let saved = SavedVirtualPort {
            id: spec.id,
            kind: spec.kind,
            read_only: spec.read_only,
            auto_activate: false,
            was_active: true,
            remember_token: false,
            token,
        };
        let _ = self.upsert_saved_vport(saved, None);
        Ok(ep)
    }
}

impl Drop for SerialBrokerApp {
    fn drop(&mut self) {
        self.maybe_save_config(true);
        self.disconnect();
    }
}

impl eframe::App for SerialBrokerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_background_results();

        let privilege_busy = matches!(
            self.dialog,
            Some(ActiveDialog::PrivilegePrompt {
                in_progress: true,
                ..
            })
        );
        if !self.paste_queue.is_empty() {
            ctx.request_repaint_after(PASTE_LINE_DELAY);
        } else if self.send_repeat_enabled {
            let now = Instant::now();
            let remain = self.next_repeat_at.saturating_duration_since(now);
            let wait = remain.min(frame_interval(self.config.ui.target_fps));
            ctx.request_repaint_after(wait);
        } else if self.session.is_connected()
            || !self.toasts.active_toasts().is_empty()
            || self.port_scan_in_flight
            || privilege_busy
        {
            ctx.request_repaint_after(frame_interval(self.config.ui.target_fps));
        } else {
            ctx.request_repaint_after(IDLE_REPAINT_INTERVAL);
        }
        self.pump_paste_queue();
        self.pump_repeat_send();
        self.poll_hotplug_ports();

        if let Some(ref handle) = self.session.handle {
            self.session.stats = handle.stats_snapshot();
            self.session
                .throughput
                .update(self.session.stats.rx_bytes, self.session.stats.tx_bytes);
        }

        let drained = self
            .session
            .drain_events_budgeted(MAX_EVENTS_PER_FRAME, MAX_BYTES_PER_FRAME);
        for event in drained {
            match event {
                BrokerEvent::StateChanged(state) => {
                    self.session.connection_state = state;
                }
                BrokerEvent::RxData { seq, payload, .. } => {
                    self.session.terminal.push_bytes(&payload);
                    for resp in self.session.terminal.drain_responses() {
                        let _ = self.send_raw_bytes(&resp);
                    }
                    self.session.push_log(GuiLogEntry {
                        seq,
                        text: format!("[{seq}] RX"),
                        payload: Some(payload),
                    });
                }
                BrokerEvent::TxData {
                    client_id, payload, ..
                } => {
                    if !broker_core::transport::rfc2217::is_rfc2217_client_id(client_id) {
                        let sender = match client_id {
                            CLIENT_ID_GUI_TERMINAL => "GUI".to_string(),
                            CLIENT_ID_GUI_SEND_BAR => "Send".to_string(),
                            id if id >= 100_000 => format!("PTY #{id}"),
                            id => format!("Client #{id}"),
                        };
                        self.session.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("[TX: {sender}]"),
                            payload: Some(payload.clone()),
                        });
                        // Never inject [TX:...] into alternate-screen TUIs (vi/nano) or for
                        // direct interactive terminal keystrokes/VT100 responses.
                        let show_in_term = self.config.ui.show_tx_in_terminal
                            && !self.session.terminal.in_alt_screen()
                            && client_id != CLIENT_ID_GUI_TERMINAL
                            && !(client_id == CLIENT_ID_GUI_SEND_BAR
                                && self.current_profile().local_echo);
                        if show_in_term {
                            let color = if client_id == CLIENT_ID_GUI_SEND_BAR {
                                "36"
                            } else {
                                "33"
                            };
                            let is_binary = payload
                                .iter()
                                .any(|&b| b < 0x20 && !matches!(b, b'\r' | b'\n' | b'\t'))
                                || std::str::from_utf8(&payload).is_err();
                            let mut line = Vec::with_capacity(payload.len() * 3 + 32);
                            line.extend_from_slice(
                                format!("\r\n\x1b[{color}m[TX:{sender}]\x1b[0m ").as_bytes(),
                            );
                            if is_binary {
                                let hex = format_hex_preview(&payload, 128);
                                line.extend_from_slice(hex.as_bytes());
                                line.extend_from_slice(b"\r\n");
                            } else {
                                line.extend_from_slice(&payload);
                                if !payload.ends_with(b"\n") {
                                    line.extend_from_slice(b"\r\n");
                                }
                            }
                            self.session.terminal.push_bytes(&line);
                        }
                    }
                }
                BrokerEvent::TxAck {
                    client_id,
                    bytes_written,
                } => {
                    if broker_core::transport::rfc2217::is_rfc2217_client_id(client_id) {
                        self.session.push_log(GuiLogEntry {
                            seq: 0,
                            text: format!("[RFC2217 #{client_id}] TX ACK: {bytes_written} bytes"),
                            payload: None,
                        });
                    }
                }
                BrokerEvent::ControlAck {
                    client_id,
                    baud_rate,
                    dtr,
                    rts,
                    ok,
                    ..
                } => {
                    if baud_rate > 0 {
                        self.session.live_baud_rate = Some(baud_rate);
                    }
                    self.session.current_dtr = dtr;
                    self.session.current_rts = rts;
                    if client_id == CLIENT_ID_GUI_TERMINAL && !ok {
                        self.toasts.warn("Serial control command failed");
                    }
                    self.session.push_log(GuiLogEntry {
                        seq: 0,
                        text: format!(
                            "[Client #{client_id}] CTRL baud={baud_rate} dtr={dtr:?} rts={rts:?} ok={ok}"
                        ),
                        payload: None,
                    });
                }
                BrokerEvent::VirtualPortAdded { id } => {
                    self.session.push_log(GuiLogEntry {
                        seq: 0,
                        text: format!("Virtual port active: {id}"),
                        payload: None,
                    });
                }
                BrokerEvent::VirtualPortRemoved { id } => {
                    self.session.push_log(GuiLogEntry {
                        seq: 0,
                        text: format!("Virtual port removed: {id}"),
                        payload: None,
                    });
                }
                BrokerEvent::BackpressureDropped {
                    client_id,
                    dropped_count,
                    policy,
                } => {
                    let msg = format!(
                        "Backpressure dropped {dropped_count} event(s) (client={client_id:?}, policy={policy:?})"
                    );
                    self.toasts.warn(msg.clone());
                    self.session.push_log(GuiLogEntry {
                        seq: 0,
                        text: msg,
                        payload: None,
                    });
                }
                BrokerEvent::StatusSnapshot { state, stats } => {
                    self.session.connection_state = state;
                    self.session.stats = stats;
                }
                BrokerEvent::Error { message, .. } => {
                    self.toasts.error(format!("Engine error: {message}"));
                    self.session.push_log(GuiLogEntry {
                        seq: 0,
                        text: format!("Error: {message}"),
                        payload: None,
                    });
                }
            }
        }

        self.render_ui(ctx);
        self.maybe_save_config(false);
    }
}

/// Blocking helper executed on a background thread to scan OS ports, permissions, and locks.
fn run_port_scan_blocking(session_ports: Vec<String>, notify_user: bool) -> PortScanSnapshot {
    let mut rw_access = HashMap::new();
    let mut lock_pids = HashMap::new();

    let ports = match scan_os_ports() {
        Ok(list) => {
            for p in &list {
                rw_access.insert(p.port_name.clone(), has_rw_access(Path::new(&p.port_name)));
                lock_pids.insert(p.port_name.clone(), active_lock_holder_pid(&p.port_name));
                if let Some(ref st) = p.stable_id {
                    lock_pids.insert(st.clone(), active_lock_holder_pid(st));
                }
            }
            Ok(list)
        }
        Err(e) => Err(e.to_string()),
    };

    for path in session_ports {
        lock_pids
            .entry(path.clone())
            .or_insert_with(|| active_lock_holder_pid(&path));
    }

    PortScanSnapshot {
        ports,
        rw_access,
        lock_pids,
        notify_user,
    }
}

/// Helper to format a `VirtualPortKind` into a short badge and endpoint preview.
pub fn vport_kind_summary(kind: &VirtualPortKind) -> (&'static str, String, String) {
    match kind {
        VirtualPortKind::TcpLoopback { port } => (
            "TCP",
            format!("127.0.0.1:{port}"),
            format!("nc 127.0.0.1 {port}"),
        ),
        VirtualPortKind::Rfc2217 { port } => (
            "RFC2217",
            format!("rfc2217://127.0.0.1:{port}"),
            format!("idf.py -p rfc2217://127.0.0.1:{port} flash"),
        ),
        VirtualPortKind::UnixSocket { path } => {
            ("SOCK", path.clone(), format!("socat - UNIX-CONNECT:{path}"))
        }
        VirtualPortKind::UnixPty { symlink_path } => {
            let p = symlink_path.as_deref().unwrap_or("/tmp/ttyV-pty");
            ("PTY", p.to_string(), format!("picocom -b 115200 {p}"))
        }
        VirtualPortKind::NamedPipe { name } => ("PIPE", name.clone(), name.clone()),
    }
}

/// Standard baud rate presets.
pub const BAUD_PRESETS: &[u32] = &[
    9_600, 19_200, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600, 1_500_000, 3_000_000,
    4_000_000, 6_000_000, 8_000_000, 12_000_000,
];

/// Data bits options.
pub const DATA_BITS_OPTIONS: &[(DataBits, &str)] = &[
    (DataBits::Five, "5"),
    (DataBits::Six, "6"),
    (DataBits::Seven, "7"),
    (DataBits::Eight, "8"),
];

/// Parity options.
pub const PARITY_OPTIONS: &[(Parity, &str)] = &[
    (Parity::None, "None"),
    (Parity::Odd, "Odd"),
    (Parity::Even, "Even"),
];

/// Stop bits options.
pub const STOP_BITS_OPTIONS: &[(StopBits, &str)] = &[(StopBits::One, "1"), (StopBits::Two, "2")];

/// Flow control options.
pub const FLOW_CONTROL_OPTIONS: &[(FlowControl, &str)] = &[
    (FlowControl::None, "None"),
    (FlowControl::Software, "XON/XOFF"),
    (FlowControl::Hardware, "RTS/CTS"),
];

#[cfg(test)]
mod send_tests {
    use super::*;

    #[test]
    fn parse_hex_accepts_flexible_separators_and_prefixes() {
        assert_eq!(
            parse_hex_bytes("01 03 00 00 00 02 C4 0B").unwrap(),
            vec![0x01, 0x03, 0x00, 0x00, 0x00, 0x02, 0xC4, 0x0B]
        );
        assert_eq!(
            parse_hex_bytes("0x01, 0x0A:0b-ff;00").unwrap(),
            vec![0x01, 0x0A, 0x0B, 0xFF, 0x00]
        );
        assert_eq!(parse_hex_bytes("01020304").unwrap(), vec![1, 2, 3, 4]);
        assert!(parse_hex_bytes("01 2").is_err());
        assert!(parse_hex_bytes("01 GG").is_err());
    }

    #[test]
    fn parse_escaped_handles_standard_and_hex_escapes() {
        assert_eq!(
            parse_escaped_string(r"AT\r\n\t\0\a\b\e\\\x02\xFF").unwrap(),
            b"AT\r\n\t\0\x07\x08\x1B\\\x02\xFF".to_vec()
        );
        assert!(parse_escaped_string(r"\x0").is_err());
        assert!(parse_escaped_string(r"\q").is_err());
        assert!(parse_escaped_string(r"abc\").is_err());
    }

    #[test]
    fn encode_send_and_hex_preview() {
        assert_eq!(
            encode_send_payload("AT", SendMode::Text, SendLineEnding::CrLf).unwrap(),
            b"AT\r\n".to_vec()
        );
        assert_eq!(
            encode_send_payload("AA 55", SendMode::Hex, SendLineEnding::None).unwrap(),
            vec![0xAA, 0x55]
        );
        assert_eq!(
            format_hex_preview(&[0x41, 0x54, 0x0D, 0x0A], 16),
            "41 54 0D 0A"
        );
        assert_eq!(
            format_hex_preview(&[1, 2, 3, 4, 5], 3),
            "01 02 03 ... (+2 more)"
        );
    }
}
