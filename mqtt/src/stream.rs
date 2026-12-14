//! The Text Stream tab's buffer: text messages split into display lines,
//! oldest dropped first. Non-text payloads are counted and skipped.

use std::collections::VecDeque;
use std::sync::Arc;

use chrono::{DateTime, Local};

use crate::mqtt::Message;

pub struct Line {
    pub time: DateTime<Local>,
    pub topic: Arc<str>,
    /// First line of its message (later lines leave time and topic blank).
    pub first: bool,
    /// One line, possibly with ANSI styling (see `ansi::lines`).
    pub text: String,
}

pub struct TextStream {
    lines: VecDeque<Line>,
    max_lines: usize,
    pub messages: u64,
    pub skipped: u64,
    /// The newest message taken, for the status bar.
    pub last: Option<Message>,
}

/// The payload as text, if it is text: UTF-8 with no control characters
/// other than line breaks, tabs and ANSI escapes.
pub fn as_text(payload: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(payload).ok()?;
    let ok = text.chars().all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t' | '\x1b'));
    ok.then_some(text)
}

impl TextStream {
    pub fn new(max_lines: usize) -> Self {
        Self { lines: VecDeque::new(), max_lines, messages: 0, skipped: 0, last: None }
    }

    /// Appends `msg` if it is text; returns whether it was taken.
    pub fn push(&mut self, msg: &Message) -> bool {
        let Some(text) = as_text(&msg.payload) else {
            self.skipped += 1;
            return false;
        };
        let topic: Arc<str> = msg.topic.as_str().into();
        let text = text.strip_suffix('\n').unwrap_or(text);
        for (i, line) in crate::ansi::lines(text).into_iter().enumerate() {
            self.lines.push_back(Line { time: msg.time, topic: topic.clone(), first: i == 0, text: line });
        }
        while self.lines.len() > self.max_lines {
            self.lines.pop_front();
        }
        self.messages += 1;
        self.last = Some(msg.clone());
        true
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.messages = 0;
        self.skipped = 0;
        self.last = None;
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, index: usize) -> Option<&Line> {
        self.lines.get(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(payload: &[u8]) -> Message {
        Message {
            time: Local::now(),
            topic: "t".into(),
            qos: 0,
            retain: false,
            dup: false,
            payload: payload.to_vec().into(),
            props: None,
        }
    }

    #[test]
    fn takes_text_skips_binary_and_caps() {
        let mut s = TextStream::new(4);
        assert!(s.push(&msg(b"one\r\ntwo\n")));
        assert!(s.push(&msg(b"\x1b[31mred\x1b[0m")));
        assert!(!s.push(&msg(&[0, 1, 2])));
        assert!(!s.push(&msg(&[0xff, 0xfe])));
        assert_eq!((s.messages, s.skipped, s.len()), (2, 2, 3));
        assert!(s.line(0).unwrap().first && !s.line(1).unwrap().first);
        assert_eq!(s.line(1).unwrap().text, "two");
        assert!(s.push(&msg(b"a\nb")));
        assert_eq!(s.len(), 4, "capped");
        assert_eq!(s.line(0).unwrap().text, "two");
    }
}
