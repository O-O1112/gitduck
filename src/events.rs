use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_EVENTS: usize = 200;

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Info,
    Success,
    Warning,
    Error,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct SyncEvent {
    pub timestamp: String,
    pub kind: EventKind,
    pub message: String,
}

#[derive(Clone, Default)]
pub struct EventLog {
    inner: Arc<Mutex<VecDeque<SyncEvent>>>,
}

impl EventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, kind: EventKind, message: impl Into<String>) {
        let msg = message.into();
        let timestamp = short_time_now();
        if let Ok(mut guard) = self.inner.lock() {
            guard.push_back(SyncEvent {
                timestamp,
                kind,
                message: msg,
            });
            while guard.len() > MAX_EVENTS {
                guard.pop_front();
            }
        }
    }

    pub fn info(&self, msg: impl Into<String>) {
        self.push(EventKind::Info, msg);
    }

    pub fn success(&self, msg: impl Into<String>) {
        self.push(EventKind::Success, msg);
    }

    #[allow(dead_code)]
    pub fn warn(&self, msg: impl Into<String>) {
        self.push(EventKind::Warning, msg);
    }

    pub fn error(&self, msg: impl Into<String>) {
        self.push(EventKind::Error, msg);
    }

    pub fn snapshot(&self) -> Vec<SyncEvent> {
        self.inner
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.clear();
        }
    }
}

fn short_time_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Display HH:MM:SS in local-ish UTC+8 offset for Windows Taiwan ergonomics, or pure mod day.
    let local = secs.wrapping_add(8 * 3600);
    let h = (local / 3600) % 24;
    let m = (local / 60) % 60;
    let s = local % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
