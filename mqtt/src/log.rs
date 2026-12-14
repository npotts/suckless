//! The log pane's backing store. Every error in the app ends up here;
//! nothing is ever shown in a popup.

use std::collections::VecDeque;

use chrono::{DateTime, Local};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

pub struct Entry {
    pub time: DateTime<Local>,
    pub level: Level,
    pub text: String,
}

pub struct Log {
    entries: VecDeque<Entry>,
    cap: usize,
    /// Warnings/errors that arrived while the pane was hidden.
    pub unseen: usize,
}

impl Log {
    pub fn new(cap: usize) -> Self {
        Self { entries: VecDeque::new(), cap, unseen: 0 }
    }

    pub fn push(&mut self, level: Level, text: impl Into<String>) {
        if self.entries.len() == self.cap {
            self.entries.pop_front();
        }
        if level != Level::Info {
            self.unseen += 1;
        }
        self.entries.push_back(Entry { time: Local::now(), level, text: text.into() });
    }

    pub fn entries(&self) -> &VecDeque<Entry> {
        &self.entries
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.unseen = 0;
    }
}
