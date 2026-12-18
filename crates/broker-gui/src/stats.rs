//! Throughput rate estimator (EMA) and human-readable byte formatting.

use std::time::Instant;

/// Tracks smoothed RX/TX byte rates using an Exponential Moving Average.
#[derive(Debug, Clone)]
pub struct ThroughputTracker {
    last_sample: Instant,
    last_rx: u64,
    last_tx: u64,
    rx_bps: f64,
    tx_bps: f64,
}

impl Default for ThroughputTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ThroughputTracker {
    pub fn new() -> Self {
        Self {
            last_sample: Instant::now(),
            last_rx: 0,
            last_tx: 0,
            rx_bps: 0.0,
            tx_bps: 0.0,
        }
    }

    /// Reset counters (e.g. on new connection).
    pub fn reset(&mut self) {
        self.last_sample = Instant::now();
        self.last_rx = 0;
        self.last_tx = 0;
        self.rx_bps = 0.0;
        self.tx_bps = 0.0;
    }

    /// Update EMA rates from cumulative byte counters (sampled at most every 250 ms).
    pub fn update(&mut self, rx_bytes: u64, tx_bytes: u64) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_sample).as_secs_f64();
        if dt < 0.25 {
            return;
        }
        let drx = rx_bytes.saturating_sub(self.last_rx) as f64 / dt;
        let dtx = tx_bytes.saturating_sub(self.last_tx) as f64 / dt;
        const ALPHA: f64 = 0.35;
        self.rx_bps = ALPHA * drx + (1.0 - ALPHA) * self.rx_bps;
        self.tx_bps = ALPHA * dtx + (1.0 - ALPHA) * self.tx_bps;
        if self.rx_bps < 0.5 {
            self.rx_bps = 0.0;
        }
        if self.tx_bps < 0.5 {
            self.tx_bps = 0.0;
        }
        self.last_rx = rx_bytes;
        self.last_tx = tx_bytes;
        self.last_sample = now;
    }

    pub fn rx_bytes_per_sec(&self) -> f64 {
        self.rx_bps
    }

    #[allow(dead_code)]
    pub fn tx_bytes_per_sec(&self) -> f64 {
        self.tx_bps
    }
}

/// Format a byte count into a compact human-readable string (`B`, `KB`, `MB`, `GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Format a byte rate (`B/s`, `KB/s`, `MB/s`).
pub fn format_rate(bps: f64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    if bps >= MB {
        format!("{:.2} MB/s", bps / MB)
    } else if bps >= KB {
        format!("{:.1} KB/s", bps / KB)
    } else {
        format!("{:.0} B/s", bps)
    }
}

/// Format an elapsed duration as `HH:MM:SS`.
pub fn format_uptime(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_and_rates() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_rate(1536.0), "1.5 KB/s");
        assert_eq!(format_uptime(3661), "01:01:01");
    }
}
