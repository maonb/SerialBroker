//! Non-blocking toast notifications and bounded Event Log.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Maximum number of events kept in the Event Log.
pub const MAX_EVENT_LOG_ENTRIES: usize = 500;

/// Maximum number of visible toast notifications at once.
pub const MAX_VISIBLE_TOASTS: usize = 4;

/// Severity level for a toast or event entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// A single toast notification.
#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub level: ToastLevel,
    pub message: String,
    pub created_at: Instant,
    /// `None` means sticky until dismissed by the user (used for errors).
    pub ttl: Option<Duration>,
}

/// A single entry in the Event Log panel.
#[derive(Debug, Clone)]
pub struct EventLogEntry {
    pub level: ToastLevel,
    pub message: String,
}

/// Manages active toasts and the bounded Event Log.
#[derive(Debug, Default)]
pub struct ToastManager {
    next_id: u64,
    toasts: VecDeque<Toast>,
    events: VecDeque<EventLogEntry>,
    unread_events: usize,
}

impl ToastManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, level: ToastLevel, message: impl Into<String>) {
        let message = message.into();
        let ttl = match level {
            ToastLevel::Info | ToastLevel::Success => Some(Duration::from_secs(4)),
            ToastLevel::Warning => Some(Duration::from_secs(7)),
            ToastLevel::Error => None,
        };

        self.next_id += 1;
        if self.toasts.len() >= MAX_VISIBLE_TOASTS {
            self.toasts.pop_front();
        }
        self.toasts.push_back(Toast {
            id: self.next_id,
            level,
            message: message.clone(),
            created_at: Instant::now(),
            ttl,
        });

        if self.events.len() >= MAX_EVENT_LOG_ENTRIES {
            self.events.pop_front();
        }
        self.events.push_back(EventLogEntry { level, message });
        self.unread_events = self.unread_events.saturating_add(1);
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.push(ToastLevel::Info, msg);
    }

    pub fn success(&mut self, msg: impl Into<String>) {
        self.push(ToastLevel::Success, msg);
    }

    pub fn warn(&mut self, msg: impl Into<String>) {
        self.push(ToastLevel::Warning, msg);
    }

    pub fn error(&mut self, msg: impl Into<String>) {
        self.push(ToastLevel::Error, msg);
    }

    /// Prune expired non-sticky toasts.
    pub fn prune_expired(&mut self) {
        let now = Instant::now();
        self.toasts.retain(|t| match t.ttl {
            Some(ttl) => now.duration_since(t.created_at) < ttl,
            None => true,
        });
    }

    pub fn dismiss(&mut self, id: u64) {
        self.toasts.retain(|t| t.id != id);
    }

    pub fn active_toasts(&self) -> &VecDeque<Toast> {
        &self.toasts
    }

    pub fn events(&self) -> &VecDeque<EventLogEntry> {
        &self.events
    }

    pub fn unread_events(&self) -> usize {
        self.unread_events
    }

    pub fn mark_events_read(&mut self) {
        self.unread_events = 0;
    }

    pub fn clear_events(&mut self) {
        self.events.clear();
        self.unread_events = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_toast_is_sticky_and_increments_unread() {
        let mut tm = ToastManager::new();
        tm.error("Port busy");
        assert_eq!(tm.active_toasts().len(), 1);
        assert!(tm.active_toasts()[0].ttl.is_none());
        assert_eq!(tm.unread_events(), 1);
        tm.mark_events_read();
        assert_eq!(tm.unread_events(), 0);
    }
}
