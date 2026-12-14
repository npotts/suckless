//! Received messages, capped by count and by payload bytes. Messages are
//! addressed by a sequence number that stays stable while old ones are evicted.

use std::collections::VecDeque;

use crate::mqtt::Message;

pub struct Store {
    msgs: VecDeque<Message>,
    /// Sequence number of `msgs[0]`.
    first_seq: u64,
    bytes: usize,
    pub max_count: usize,
    pub max_bytes: usize,
}

impl Store {
    pub fn new(max_count: usize, max_bytes: usize) -> Self {
        Self { msgs: VecDeque::new(), first_seq: 0, bytes: 0, max_count, max_bytes }
    }

    pub fn push(&mut self, msg: Message) {
        self.bytes += msg.payload.len() + msg.topic.len();
        self.msgs.push_back(msg);
        while self.msgs.len() > 1 && (self.msgs.len() > self.max_count || self.bytes > self.max_bytes) {
            if let Some(old) = self.msgs.pop_front() {
                self.bytes -= old.payload.len() + old.topic.len();
                self.first_seq += 1;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.msgs.len()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn first_seq(&self) -> u64 {
        self.first_seq
    }

    /// Sequence number the next pushed message will get.
    pub fn end_seq(&self) -> u64 {
        self.first_seq + self.msgs.len() as u64
    }

    pub fn by_index(&self, index: usize) -> Option<&Message> {
        self.msgs.get(index)
    }

    pub fn by_seq(&self, seq: u64) -> Option<&Message> {
        seq.checked_sub(self.first_seq).and_then(|i| self.msgs.get(i as usize))
    }

    pub fn clear(&mut self) {
        self.first_seq = self.end_seq();
        self.msgs.clear();
        self.bytes = 0;
    }
}
