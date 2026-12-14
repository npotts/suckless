//! The Observe table's filter: space-separated terms, all of which a
//! message must match to be shown. It only hides rows; the buffer keeps
//! everything.
//!
//! - `word` — topic or payload contains it (any case)
//! - `topic:a/+/b` — the topic matches this MQTT filter (exact without wildcards)
//! - `payload:word` — the payload contains it
//! - `/regex/`, `topic:/regex/`, `payload:/regex/` — a regex instead
//! - `-term` — leaves out what the term matches
//! - `"two words"` — quotes keep spaces in one term

use std::collections::VecDeque;

use regex::Regex;

use crate::decode::{topic_matches, validate_filter};
use crate::mqtt::Message;
use crate::store::Store;

/// Payload bytes searched per message; big payloads match on their start.
pub const PAYLOAD_SCAN: usize = 64 * 1024;

enum Field {
    Any,
    Topic,
    Payload,
}

enum Matcher {
    Regex(Regex),
    /// An MQTT topic filter.
    Topic(String),
}

struct Term {
    negate: bool,
    field: Field,
    matcher: Matcher,
}

pub struct Query {
    terms: Vec<Term>,
}

impl Query {
    /// `None` for an empty query (everything matches).
    pub fn parse(text: &str) -> Result<Option<Query>, String> {
        let terms = split(text)?.iter().map(|t| term(t)).collect::<Result<Vec<_>, _>>()?;
        Ok((!terms.is_empty()).then_some(Query { terms }))
    }

    pub fn matches(&self, msg: &Message) -> bool {
        // The payload as text, worked out once and only if a term needs it.
        let mut text = None;
        let mut payload = || *text.get_or_insert_with(|| payload_text(&msg.payload));
        self.terms.iter().all(|t| {
            let hit = match (&t.field, &t.matcher) {
                (_, Matcher::Topic(f)) => topic_matches(f, &msg.topic),
                (Field::Topic, Matcher::Regex(re)) => re.is_match(&msg.topic),
                (Field::Payload, Matcher::Regex(re)) => payload().is_some_and(|p| re.is_match(p)),
                (Field::Any, Matcher::Regex(re)) => re.is_match(&msg.topic) || payload().is_some_and(|p| re.is_match(p)),
            };
            hit != t.negate
        })
    }
}

/// The start of `payload` as text; `None` when it isn't UTF-8 (binary
/// payloads only match on their topic).
fn payload_text(payload: &[u8]) -> Option<&str> {
    let head = &payload[..payload.len().min(PAYLOAD_SCAN)];
    match std::str::from_utf8(head) {
        Ok(s) => Some(s),
        // Cut inside a character at the scan limit: still text.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).ok(),
        Err(_) => None,
    }
}

/// Splits on whitespace outside double quotes, dropping the quotes.
fn split(text: &str) -> Result<Vec<String>, String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut started) = (false, false);
    for c in text.chars() {
        match c {
            '"' => (quoted, started) = (!quoted, true),
            c if c.is_whitespace() && !quoted => {
                if started {
                    terms.push(std::mem::take(&mut current));
                }
                started = false;
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err("unclosed \"".into());
    }
    if started {
        terms.push(current);
    }
    Ok(terms)
}

fn term(text: &str) -> Result<Term, String> {
    let (negate, rest) = match text.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, text),
    };
    let (field, value) = if let Some(v) = rest.strip_prefix("topic:") {
        (Field::Topic, v)
    } else if let Some(v) = rest.strip_prefix("payload:") {
        (Field::Payload, v)
    } else {
        (Field::Any, rest)
    };
    if value.is_empty() {
        return Err(format!("'{text}' has nothing to match"));
    }
    let regex = value.len() >= 2 && value.starts_with('/') && value.ends_with('/');
    let matcher = if regex {
        let pattern = &value[1..value.len() - 1];
        Matcher::Regex(Regex::new(pattern).map_err(|e| format!("regex in '{text}': {e}"))?)
    } else if matches!(field, Field::Topic) {
        validate_filter(value).map_err(|e| format!("topic filter in '{text}': {e}"))?;
        Matcher::Topic(value.to_string())
    } else {
        // Plain text, any case.
        Matcher::Regex(Regex::new(&format!("(?i){}", regex::escape(value))).map_err(|e| e.to_string())?)
    };
    Ok(Term { negate, field, matcher })
}

/// `topic:<topic>` for "Only this topic", quoted when it has spaces.
pub fn topic_term(topic: &str) -> String {
    if topic.contains(char::is_whitespace) { format!("topic:\"{topic}\"") } else { format!("topic:{topic}") }
}

/// The rows the table shows: the sequence numbers of the messages in the
/// store that match the query, kept up to date as messages come and go.
/// Each message is tested once; a new query starts over.
pub struct Filtered {
    text: String,
    query: Option<Query>,
    pub error: Option<String>,
    rows: VecDeque<u64>,
    /// The next sequence number to test.
    scanned: u64,
}

impl Filtered {
    pub fn new() -> Self {
        Self { text: String::new(), query: None, error: None, rows: VecDeque::new(), scanned: 0 }
    }

    /// Whether rows are being hidden (a valid, non-empty query).
    pub fn active(&self) -> bool {
        self.query.is_some()
    }

    /// Brings the rows in line with `text` and what `store` holds now.
    pub fn sync(&mut self, text: &str, store: &Store) {
        if text != self.text {
            self.text = text.to_string();
            (self.query, self.error) = match Query::parse(text) {
                Ok(q) => (q, None),
                // While a query doesn't parse, nothing is hidden.
                Err(e) => (None, Some(e)),
            };
            self.rows.clear();
            self.scanned = store.first_seq();
        }
        let Some(query) = &self.query else { return };
        let first = store.first_seq();
        while self.rows.front().is_some_and(|s| *s < first) {
            self.rows.pop_front();
        }
        for seq in self.scanned.max(first)..store.end_seq() {
            if store.by_seq(seq).is_some_and(|m| query.matches(m)) {
                self.rows.push_back(seq);
            }
        }
        self.scanned = store.end_seq();
    }

    /// Rows shown, out of everything in `store`.
    pub fn len(&self, store: &Store) -> usize {
        if self.active() { self.rows.len() } else { store.len() }
    }

    /// The sequence number shown in row `row`.
    pub fn seq(&self, store: &Store, row: usize) -> Option<u64> {
        if self.active() {
            self.rows.get(row).copied()
        } else {
            (row < store.len()).then(|| store.first_seq() + row as u64)
        }
    }

    /// The row showing `seq`, if it is shown.
    pub fn row(&self, store: &Store, seq: u64) -> Option<usize> {
        if self.active() {
            self.rows.binary_search(&seq).ok()
        } else {
            seq.checked_sub(store.first_seq()).map(|i| i as usize).filter(|i| *i < store.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(topic: &str, payload: &[u8]) -> Message {
        Message {
            time: chrono::Local::now(),
            topic: topic.into(),
            qos: 0,
            retain: false,
            dup: false,
            payload: bytes::Bytes::copy_from_slice(payload),
            props: None,
        }
    }

    fn hits(query: &str, msgs: &[Message]) -> Vec<usize> {
        let q = Query::parse(query).unwrap().unwrap();
        msgs.iter().enumerate().filter(|(_, m)| q.matches(m)).map(|(i, _)| i).collect()
    }

    #[test]
    fn terms() {
        let msgs = [
            msg("sensors/a/temp", b"20.5"),
            msg("sensors/b/temp", b"offline"),
            msg("sensors/a/rh", b"{\"Temp\": 1}"),
            msg("cam/1 front", &[0x89, b'P', b'N', b'G', 0xff]),
        ];
        assert_eq!(hits("temp", &msgs), [0, 1, 2], "topic or payload, any case");
        assert_eq!(hits("topic:sensors/+/temp", &msgs), [0, 1]);
        assert_eq!(hits("topic:sensors/a/temp", &msgs), [0], "exact without wildcards");
        assert_eq!(hits("topic:sensors", &msgs), Vec::<usize>::new(), "a topic filter, not a substring");
        assert_eq!(hits("topic:sensors/# -payload:offline", &msgs), [0, 2]);
        assert_eq!(hits("payload:temp", &msgs), [2]);
        assert_eq!(hits("/^\\d+\\.\\d$/", &msgs), [0]);
        assert_eq!(hits("topic:/rh$/", &msgs), [2]);
        assert_eq!(hits("\"1 front\"", &msgs), [3], "quotes keep spaces; binary payloads match on topic");
        assert_eq!(hits("-temp", &msgs), [3]);
        assert_eq!(hits(&topic_term("cam/1 front"), &msgs), [3]);
        assert!(Query::parse("  ").unwrap().is_none());
        for bad in ["topic:", "-", "/(/", "topic:a/#/b", "\"open"] {
            assert!(Query::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rows_follow_the_store() {
        let mut store = Store::new(4, usize::MAX);
        let mut f = Filtered::new();
        for i in 0..3 {
            store.push(msg(&format!("t/{i}"), if i % 2 == 0 { b"even" } else { b"odd" }));
        }
        f.sync("", &store);
        assert!(!f.active());
        assert_eq!((f.len(&store), f.seq(&store, 2), f.row(&store, 1)), (3, Some(2), Some(1)));

        f.sync("even", &store);
        assert_eq!((f.len(&store), f.seq(&store, 1), f.row(&store, 1)), (2, Some(2), None));
        // New messages are tested as they come; evicted ones drop out.
        store.push(msg("t/3", b"odd"));
        store.push(msg("t/4", b"even"));
        f.sync("even", &store);
        assert_eq!((0..f.len(&store)).map(|r| f.seq(&store, r).unwrap()).collect::<Vec<_>>(), [2, 4]);
        store.clear();
        f.sync("even", &store);
        assert_eq!(f.len(&store), 0);

        // A query that doesn't parse hides nothing and says why.
        store.push(msg("t/5", b"x"));
        f.sync("topic:", &store);
        assert!(!f.active() && f.error.is_some());
        assert_eq!(f.len(&store), 1);
    }
}
